//! netrust-desktop — native window for netRust, a Linux client for IDLIX.
//!
//! Starts the local Python server (if it is not already running) with this
//! process' environment — so mpv and the webview inherit WAYLAND_DISPLAY — then
//! shows the UI in its own GTK window instead of handing it to a browser.

use std::cell::RefCell;
use std::env;
use std::fs::OpenOptions;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gdk, Application, ApplicationWindow};
use webkit2gtk::{SettingsExt, WebView, WebViewExt};

fn port() -> u16 {
    env::var("NETRUST_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8088)
}

fn is_up(port: u16) -> bool {
    TcpStream::connect_timeout(
        &format!("127.0.0.1:{port}").parse().unwrap(),
        Duration::from_millis(300),
    )
    .is_ok()
}

/// Locate netrust-web.py next to the binary, one or two levels up, in the working
/// directory, or wherever NETRUST_HOME points.
fn find_server() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(home) = env::var("NETRUST_HOME") {
        candidates.push(PathBuf::from(home).join("netrust-web.py"));
    }
    if let Ok(exe) = env::current_exe() {
        let dir = exe.parent().unwrap_or(Path::new(".")).to_path_buf();
        candidates.push(dir.join("netrust-web.py"));
        if let Some(up) = dir.parent() {
            candidates.push(up.join("netrust-web.py"));
            if let Some(up2) = up.parent() {
                candidates.push(up2.join("netrust-web.py"));
            }
        }
    }
    if let Ok(cwd) = env::current_dir() {
        candidates.push(cwd.join("netrust-web.py"));
    }
    if let Some(home) = env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join("Projects/netrust/netrust-web.py"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// Kills the server it started when the window goes away (also on panic).
struct Sidecar(Option<Child>);

impl Drop for Sidecar {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn spawn_server(script: &Path, port: u16) -> Option<Child> {
    let log_path = env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .map(|d| d.join("netrust-desktop.log"));
    let out = log_path
        .as_ref()
        .and_then(|p| OpenOptions::new().create(true).append(true).open(p).ok());
    let (stdout, stderr) = match out {
        Some(f) => {
            let f2 = f.try_clone().ok();
            (Stdio::from(f), f2.map(Stdio::from).unwrap_or(Stdio::null()))
        }
        None => (Stdio::null(), Stdio::null()),
    };
    Command::new(env::var("NETRUST_PYTHON").unwrap_or_else(|_| "python3".into()))
        .arg(script)
        .arg("--port")
        .arg(port.to_string())
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .spawn()
        .ok()
}

fn wait_for_server(port: u16) -> bool {
    let deadline = Instant::now() + Duration::from_secs(25);
    while Instant::now() < deadline {
        if is_up(port) {
            return true;
        }
        thread::sleep(Duration::from_millis(200));
    }
    false
}

fn main() {
    let port = port();
    let url = env::var("NETRUST_URL").unwrap_or_else(|_| format!("http://127.0.0.1:{port}/"));

    let sidecar = Rc::new(RefCell::new(Sidecar(None)));
    if !is_up(port) {
        match find_server() {
            Some(script) => {
                let child = spawn_server(&script, port);
                *sidecar.borrow_mut() = Sidecar(child);
                if !wait_for_server(port) {
                    eprintln!("netrust: server tidak siap — cek ~/.cache/netrust-desktop.log");
                }
            }
            None => eprintln!("netrust: netrust-web.py tidak ditemukan (set NETRUST_HOME)"),
        }
    }

    let app = Application::builder().application_id("id.netrust.NetRust").build();
    let sidecar_for_app = Rc::clone(&sidecar);

    app.connect_activate(move |app| {
        let window = ApplicationWindow::builder()
            .application(app)
            .title("netRust")
            .default_width(1280)
            .default_height(800)
            .build();

        let view = WebView::new();
        if let Some(settings) = WebViewExt::settings(&view) {
            settings.set_enable_webaudio(true);
            settings.set_enable_developer_extras(cfg!(debug_assertions));
        }
        view.load_uri(&url);
        window.add(&view);
        view.show();

        let sidecar_on_close = Rc::clone(&sidecar_for_app);
        window.connect_destroy(move |_| {
            // dropping the guard kills the python sidecar
            *sidecar_on_close.borrow_mut() = Sidecar(None);
        });

        window.present();
    });

    // no display at all: fail loudly instead of hanging
    if gtk::init().is_err() {
        eprintln!("netrust: tidak ada display (WAYLAND_DISPLAY / DISPLAY kosong)");
        std::process::exit(1);
    }

    app.run();
}
