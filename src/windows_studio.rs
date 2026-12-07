use std::{
    env,
    ffi::c_void,
    io::{self, IsTerminal, Write},
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    ptr::null,
};

use anyhow::{Context, Result};

#[link(name = "shell32")]
unsafe extern "system" {
    fn ShellExecuteW(
        window: *const c_void,
        operation: *const u16,
        file: *const u16,
        parameters: *const u16,
        directory: *const u16,
        show_command: i32,
    ) -> isize;
}

pub(crate) async fn launch() -> Result<()> {
    if let Err(error) = serve().await {
        eprintln!("Không khởi động được OpenCreator Studio. {error:#}");
        if io::stdin().is_terminal() {
            eprint!("Nhấn Enter để đóng…");
            let _ = io::stderr().flush();
            let _ = io::stdin().read_line(&mut String::new());
        }
        return Err(error);
    }
    Ok(())
}

async fn serve() -> Result<()> {
    let data = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .context("Windows chưa đặt thư mục LOCALAPPDATA")?
        .join("OpenCreator");
    let bind = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    crate::server::serve_with_ready(bind, data, 2, open_studio).await
}

fn open_studio(bind: SocketAddr) {
    let url = format!("http://{bind}/");
    println!("OpenCreator Studio · {url}");
    println!("Giữ cửa sổ này mở khi dùng Studio. Nhấn Ctrl+C để dừng.");
    let wide_url: Vec<u16> = url.encode_utf16().chain([0]).collect();
    // A null verb asks Windows to open the generated loopback URL with the default browser.
    let status = unsafe { ShellExecuteW(null(), null(), wide_url.as_ptr(), null(), null(), 1) };
    if status <= 32 {
        eprintln!("Mở địa chỉ trên bằng trình duyệt để dùng Studio.");
    }
}
