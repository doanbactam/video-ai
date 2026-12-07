#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{
    env,
    ffi::c_void,
    io::{BufRead, BufReader},
    net::SocketAddrV4,
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    ptr::null_mut,
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use tauri::{Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, webview::NewWindowResponse};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

struct Backend(Child);

impl Backend {
    fn start() -> Result<(Self, SocketAddrV4)> {
        let directory = env::current_exe()?
            .parent()
            .context("Không xác định được thư mục cài đặt")?
            .to_owned();
        for name in [
            "opencreator.exe",
            "ffmpeg.exe",
            "ffprobe.exe",
            "yt-dlp/yt-dlp.exe",
            "deno.exe",
        ] {
            ensure!(
                directory.join(name).is_file(),
                "Thiếu {name} trong thư mục cài đặt."
            );
        }
        let data = PathBuf::from(env::var_os("LOCALAPPDATA").context("Thiếu LOCALAPPDATA")?)
            .join("OpenCreator");
        let old_path = env::var_os("PATH").unwrap_or_default();
        let downloader = directory.join("yt-dlp");
        let path = env::join_paths(
            [directory.clone(), downloader.clone()]
                .into_iter()
                .chain(env::split_paths(&old_path)),
        )?;
        let child = Command::new(directory.join("opencreator.exe"))
            .args([
                "serve",
                "--bind",
                "127.0.0.1:0",
                "--shutdown-on-stdin",
                "--data",
            ])
            .arg(data)
            .env("PATH", path)
            .env("OPENCREATOR_YTDLP_PATH", downloader.join("yt-dlp.exe"))
            .env("OPENCREATOR_DENO_PATH", directory.join("deno.exe"))
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("Không khởi động được dịch vụ OpenCreator")?;
        let mut backend = Self(child);
        let stderr = backend
            .0
            .stderr
            .take()
            .context("Thiếu luồng trạng thái của dịch vụ")?;
        let (sender, result) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut sender = Some(sender);
            let mut last_line = String::new();
            for line in BufReader::new(stderr).lines().map_while(|line| line.ok()) {
                if let Some(address) = line
                    .strip_prefix("Listening on http://")
                    .and_then(|value| value.parse::<SocketAddrV4>().ok())
                {
                    if address.ip().is_loopback() && address.port() != 0 {
                        if let Some(sender) = sender.take() {
                            let _ = sender.send(Ok(address));
                        }
                    }
                } else if !line.is_empty() {
                    last_line = line;
                }
            }
            if let Some(sender) = sender {
                let _ = sender.send(Err(anyhow::anyhow!(
                    "Dịch vụ đã thoát khi khởi động. {last_line}"
                )));
            }
        });
        let address = result
            .recv_timeout(Duration::from_secs(20))
            .context("Hết thời gian chờ dịch vụ OpenCreator")??;
        Ok((backend, address))
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.0.stdin.take();
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            if !matches!(self.0.try_wait(), Ok(None)) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run() -> Result<()> {
    let app = tauri::Builder::default()
        .setup(|app| {
            let (backend, address) = Backend::start()?;
            let url: tauri::Url = format!("http://{address}/").parse()?;
            let origin = url.origin();
            let popup_origin = origin.clone();
            WebviewWindowBuilder::new(app, "studio", WebviewUrl::External(url))
                .title("OpenCreator Studio")
                .inner_size(1280.0, 840.0)
                .min_inner_size(700.0, 500.0)
                .disable_drag_drop_handler()
                .on_navigation(move |destination| destination.origin() == origin)
                .on_new_window(move |destination, _| {
                    if destination.origin() == popup_origin {
                        NewWindowResponse::Allow
                    } else {
                        NewWindowResponse::Deny
                    }
                })
                .build()?;
            app.manage(Mutex::new(Some(backend)));
            Ok(())
        })
        .build(tauri::generate_context!())
        .context("Không mở được OpenCreator Studio")?;

    app.run(|handle, event| {
        if matches!(event, RunEvent::Exit) {
            handle
                .state::<Mutex<Option<Backend>>>()
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .take();
        }
    });
    Ok(())
}

#[link(name = "user32")]
unsafe extern "system" {
    fn MessageBoxW(window: *mut c_void, text: *const u16, title: *const u16, flags: u32) -> i32;
}

fn main() {
    if let Err(error) = run() {
        let text: Vec<u16> = format!("{error:#}").encode_utf16().chain([0]).collect();
        let title: Vec<u16> = "OpenCreator Studio".encode_utf16().chain([0]).collect();
        // The UTF-16 buffers remain valid until Windows closes the dialog.
        unsafe { MessageBoxW(null_mut(), text.as_ptr(), title.as_ptr(), 0x10) };
        std::process::exit(1);
    }
}
