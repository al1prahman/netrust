//! netrust-desktop — the GTK window.
//!
//! The whole backend lives in this binary: the server starts on a background
//! thread, the webview loads 127.0.0.1, and nothing is handed to a browser. If
//! the port is already taken, another instance is running and this window
//! simply attaches to it.

use std::env;
use std::net::TcpStream;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{Application, ApplicationWindow};
use webkit2gtk::{SettingsExt, WebView, WebViewExt};

use netrust::{api, server};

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

fn main() {
    api::jar_load();

    let wanted = port();
    let mut app: Option<Arc<server::App>> = None;
    let mut url = env::var("NETRUST_URL").unwrap_or_default();

    if url.is_empty() {
        if is_up(wanted) {
            url = format!("http://127.0.0.1:{wanted}/");
        } else {
            match server::find_root() {
                Some(root) => match server::serve(root, wanted) {
                    Ok((bound, handle)) => {
                        url = format!("http://127.0.0.1:{bound}/");
                        app = Some(handle);
                    }
                    Err(e) => eprintln!("netrust: server gagal start: {e}"),
                },
                None => eprintln!("netrust: ui.html tidak ditemukan (set NETRUST_HOME)"),
            }
        }
    }
    if url.is_empty() {
        url = format!("http://127.0.0.1:{wanted}/");
    }

    let app_handle = Rc::new(app);
    let gtk_app = Application::builder()
        .application_id("id.netrust.NetRust")
        .build();
    let handle_for_window = Rc::clone(&app_handle);

    gtk_app.connect_activate(move |gtk_app| {
        let window = ApplicationWindow::builder()
            .application(gtk_app)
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
        // GTK3 wants the widget added and shown; a property-based set_child
        // leaves the window empty and the webview never paints.
        window.add(&view);
        view.show();

        let handle_on_close = Rc::clone(&handle_for_window);
        window.connect_destroy(move |_| {
            if let Some(app) = handle_on_close.as_ref() {
                app.shutdown();
            }
        });

        window.present();
    });

    if gtk::init().is_err() {
        eprintln!("netrust: tidak ada display (WAYLAND_DISPLAY / DISPLAY kosong)");
        std::process::exit(1);
    }
    gtk_app.run();
}
