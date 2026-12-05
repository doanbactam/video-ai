use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, DirBuilder},
    net::SocketAddrV4,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    process::{Child, Command},
    signal::unix::{Signal, SignalKind, signal},
    sync::oneshot,
    time::timeout,
};

const STARTUP: Duration = Duration::from_secs(15);
const SHUTDOWN: Duration = Duration::from_secs(5);
const READY_PREFIX: &str = "Listening on http://";
const BROWSERS: &[&str] = &[
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
    "/usr/bin/google-chrome-stable",
    "/usr/bin/google-chrome",
    "/opt/google/chrome/google-chrome",
];

#[derive(Parser)]
#[command(version, about)]
struct Options {
    /// Path to the Rust service executable, defaulting to a sibling named opencreator.
    #[arg(long, value_name = "FILE")]
    server: Option<PathBuf>,
    /// Path to Chromium or Chrome.
    #[arg(long, value_name = "FILE")]
    browser: Option<PathBuf>,
    /// Directory for permanent project files and exports.
    #[arg(long, value_name = "DIR")]
    data: Option<PathBuf>,
    /// Maximum simultaneous service jobs.
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u8).range(1..=64))]
    jobs: u8,
    /// Verify the browser and service startup, then close without opening a window.
    #[arg(long)]
    check: bool,
}

struct Shutdown {
    interrupt: Signal,
    terminate: Signal,
    hangup: Signal,
}

impl Shutdown {
    fn new() -> Result<Self> {
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
            hangup: signal(SignalKind::hangup())?,
        })
    }

    async fn requested(&mut self) {
        tokio::select! {
            _ = self.interrupt.recv() => {}
            _ = self.terminate.recv() => {}
            _ = self.hangup.recv() => {}
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let options = Options::parse();
    let server_path = match options.server {
        Some(path) => executable(&path, "OpenCreator service")?,
        None => {
            let mut sibling = env::current_exe().context("locate desktop launcher")?;
            sibling.set_file_name("opencreator");
            executable(&sibling, "OpenCreator service")
                .context("copy opencreator beside the launcher or supply --server")?
        }
    };
    let browser_path = match options.browser {
        Some(path) => executable(&path, "Chromium")?,
        None => BROWSERS
            .iter()
            .find_map(|path| executable(Path::new(path), "Chromium").ok())
            .context("install Chromium or Chrome, or supply --browser")?,
    };
    let data_path = prepare_data(options.data)?;
    let mut shutdown = Shutdown::new().context("register desktop shutdown handlers")?;
    let mut server = command(&server_path)
        .args(["serve", "--bind", "127.0.0.1:0", "--data"])
        .arg(&data_path)
        .arg("--jobs")
        .arg(options.jobs.to_string())
        .stdout(Stdio::inherit())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("start service at {}", server_path.display()))?;
    let ready = monitor_server(&mut server);
    let result = run(
        &mut server,
        ready,
        &browser_path,
        &mut shutdown,
        options.check,
    )
    .await;
    stop(&mut server, libc::SIGINT).await;
    result
}

fn executable(path: &Path, name: &str) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    let canonical = path
        .canonicalize()
        .with_context(|| format!("find {name} at {}", path.display()))?;
    let metadata = canonical.metadata()?;
    ensure!(
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0,
        "{name} is not an executable file at {}",
        canonical.display()
    );
    Ok(canonical)
}

fn prepare_data(provided: Option<PathBuf>) -> Result<PathBuf> {
    let data = match provided {
        Some(path) => path,
        None => {
            let base = env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .or_else(|| {
                    env::var_os("HOME")
                        .map(PathBuf::from)
                        .filter(|path| path.is_absolute())
                        .map(|path| path.join(".local/share"))
                })
                .context("set --data or an absolute XDG_DATA_HOME")?;
            base.join("opencreator")
        }
    };
    let mut builder = DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder
        .create(&data)
        .with_context(|| format!("create data directory {}", data.display()))?;
    fs::canonicalize(data).context("resolve data directory")
}

fn command(path: &Path) -> Command {
    let mut command = Command::new(path);
    command
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .process_group(0);
    command
}

fn monitor_server(server: &mut Child) -> oneshot::Receiver<SocketAddrV4> {
    let (ready_sender, ready) = oneshot::channel();
    if let Some(stderr) = server.stderr.take() {
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            let mut sender = Some(ready_sender);
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(address) = listener_from_line(&line) {
                    if let Some(sender) = sender.take() {
                        let _ = sender.send(address);
                    }
                } else {
                    eprintln!("{line}");
                }
            }
        });
    }
    ready
}

fn listener_from_line(line: &str) -> Option<SocketAddrV4> {
    let address: SocketAddrV4 = line.strip_prefix(READY_PREFIX)?.parse().ok()?;
    (*address.ip() == std::net::Ipv4Addr::LOCALHOST && address.port() != 0).then_some(address)
}

async fn run(
    server: &mut Child,
    ready: oneshot::Receiver<SocketAddrV4>,
    browser_path: &Path,
    shutdown: &mut Shutdown,
    check: bool,
) -> Result<()> {
    let startup = async {
        let bind = ready
            .await
            .context("service closed before reporting its address")?;
        http_status(bind, "/healthz", "204").await?;
        http_status(bind, "/", "200").await?;
        Ok::<_, anyhow::Error>(bind)
    };
    let bind = tokio::select! {
        result = timeout(STARTUP, startup) => result.context("service startup timed out")??,
        result = server.wait() => bail!("service exited during startup ({})", result?),
        _ = shutdown.requested() => return Ok(()),
    };
    ensure!(server.try_wait()?.is_none(), "service exited after startup");
    println!("OpenCreator desktop is ready at http://{bind}/");

    if check {
        return tokio::select! {
            result = timeout(STARTUP, command(browser_path).arg("--version").status()) => {
                ensure!(result.context("Chromium version check timed out")??.success(), "Chromium version check failed");
                Ok(())
            }
            result = server.wait() => bail!("service exited during verification ({})", result?),
            _ = shutdown.requested() => Ok(()),
        };
    }

    let profile = tempfile::Builder::new()
        .prefix("opencreator-desktop-")
        .tempdir()
        .context("create isolated Chromium profile")?;
    let mut browser = command(browser_path)
        .args(browser_arguments(bind, profile.path()))
        .spawn()
        .with_context(|| {
            format!(
                "open Chromium application window with {}",
                browser_path.display()
            )
        })?;

    enum Exit {
        Browser(ExitStatus),
        Service(ExitStatus),
        Signal,
    }
    let exit = tokio::select! {
        result = browser.wait() => Exit::Browser(result?),
        result = server.wait() => Exit::Service(result?),
        _ = shutdown.requested() => Exit::Signal,
    };
    stop(&mut browser, libc::SIGTERM).await;
    match exit {
        Exit::Browser(status) if status.success() => Ok(()),
        Exit::Browser(status) => bail!("Chromium application window exited ({status})"),
        Exit::Service(status) => {
            bail!("OpenCreator service exited while the window was open ({status})")
        }
        Exit::Signal => Ok(()),
    }
}

fn browser_arguments(bind: SocketAddrV4, profile: &Path) -> Vec<OsString> {
    let mut profile_arg = OsString::from("--user-data-dir=");
    profile_arg.push(profile.as_os_str());
    [
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-background-mode",
        "--disable-background-networking",
        "--disable-extensions",
        "--disable-sync",
        "--no-proxy-server",
    ]
    .map(OsStr::new)
    .into_iter()
    .map(OsString::from)
    .chain([profile_arg, OsString::from(format!("--app=http://{bind}/"))])
    .collect()
}

async fn http_status(bind: SocketAddrV4, path: &str, expected: &str) -> Result<()> {
    let mut connection = TcpStream::connect(bind)
        .await
        .with_context(|| format!("connect to the owned service at {bind}"))?;
    let request = format!("GET {path} HTTP/1.1\r\nHost: {bind}\r\nConnection: close\r\n\r\n");
    connection.write_all(request.as_bytes()).await?;
    let mut line = String::new();
    BufReader::new(connection).read_line(&mut line).await?;
    ensure!(
        line.starts_with("HTTP/1.1 ") && line.split_ascii_whitespace().nth(1) == Some(expected),
        "unexpected response from the owned service at {path}"
    );
    Ok(())
}

async fn stop(child: &mut Child, signal: libc::c_int) {
    if !matches!(child.try_wait(), Ok(None)) {
        return;
    }
    if let Some(pid) = child.id().and_then(|pid| libc::pid_t::try_from(pid).ok()) {
        // The PID belongs to this live child. SIGINT lets Axum cancel its active jobs.
        unsafe { libc::kill(pid, signal) };
    }
    if !matches!(timeout(SHUTDOWN, child.wait()).await, Ok(Ok(_))) {
        if let Some(pid) = child.id().and_then(|pid| libc::pid_t::try_from(pid).ok()) {
            // The negative PID targets only the process group created for this child.
            unsafe { libc::kill(-pid, libc::SIGKILL) };
        }
        let _ = child.kill().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_the_owned_ipv4_loopback_address() {
        assert!(listener_from_line("Listening on http://127.0.0.1:41901").is_some());
        for rejected in [
            "Listening on http://0.0.0.0:41901",
            "Listening on http://127.0.0.1:0",
            "Listening on http://[::1]:41901",
            "Listening on http://127.0.0.2:41901",
            "other process at http://127.0.0.1:41901",
        ] {
            assert!(listener_from_line(rejected).is_none(), "{rejected}");
        }
    }
}
