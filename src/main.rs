//! Native entry point: one `tao` window hosting a nonpersistent `wry`
//! `WKWebView`, and the typed IPC bridge between the page and Rust.
//!
//! The process never creates a TCP or UDP listener, and it never touches a
//! user browser profile: the page is assembled in memory and rendered with a
//! nonpersistent WebKit data store.

mod kraken;
mod ui;

use std::cell::RefCell;
use std::io::{self, Write as _};
use std::rc::Rc;
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopProxy};
use tao::window::WindowBuilder;
use wry::{NewWindowResponse, WebViewBuilder};

/// Events delivered to the main (UI) thread from other threads.
#[derive(Debug)]
enum UserEvent {
    /// SIGINT or SIGTERM reached the process.
    Exit,
}

/// Bounded diagnostic line on stderr. Never carries market data.
fn diag(line: &str) {
    let _ = writeln!(io::stderr(), "ada-accumulation: {line}");
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Main-thread state. Everything here is dropped on exit.
#[derive(Default)]
struct UiState {
    last_generation: u64,
}

/// Watch SIGINT and SIGTERM off the main thread and ask the event loop to exit.
fn spawn_signal_watcher(proxy: EventLoopProxy<UserEvent>) {
    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("signal runtime");
        runtime.block_on(async {
            let mut terminate =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("SIGTERM handler");
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
            let _ = proxy.send_event(UserEvent::Exit);
        });
    });
}

fn main() {
    let event_loop = tao::event_loop::EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    spawn_signal_watcher(proxy);

    let window = WindowBuilder::new()
        .with_title("Ada Accumulation")
        .with_inner_size(LogicalSize::new(1280.0, 800.0))
        .with_min_inner_size(LogicalSize::new(800.0, 600.0))
        .with_resizable(true)
        .build(&event_loop)
        .expect("window");

    let state = Rc::new(RefCell::new(UiState::default()));
    let ipc_state = Rc::clone(&state);

    let webview = WebViewBuilder::new()
        // Page assembled in memory; see `ui::assemble_html`.
        .with_html(ui::assemble_html())
        // Nonpersistent `WKWebsiteDataStore`: nothing is written to disk.
        .with_incognito(true)
        // Release inspection facilities stay closed.
        .with_devtools(false)
        .with_hotkeys_zoom(false)
        // Only the in-memory initial document (`about:blank`) may load; every
        // other navigation, including `http:`, `https:` and `file:`, is cancelled.
        .with_navigation_handler(|url| url == "about:blank")
        // No popups, no new windows, no downloads.
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
        .with_download_started_handler(|_, _| false)
        .with_download_completed_handler(|_, _, _| {})
        .with_ipc_handler(move |request| {
            match ui::parse_request(request.body()) {
                Ok(refresh) => {
                    // A generation must advance; replays of an older generation are dropped.
                    let mut state = ipc_state.borrow_mut();
                    if refresh.generation <= state.last_generation {
                        diag(&format!(
                            "ipc stale generation {} dropped",
                            refresh.generation
                        ));
                        return;
                    }
                    state.last_generation = refresh.generation;
                    diag(&format!(
                        "ipc refresh accepted generation={} slot={}/{}",
                        refresh.generation,
                        refresh.market.label(),
                        refresh.interval.label()
                    ));
                }
                Err(reason) => diag(&format!("ipc rejected: {reason}")),
            }
        })
        .build(&window)
        .expect("webview");

    let mut app = Some((webview, state));
    diag(&format!("window created at unix={}", now_unix()));

    event_loop.run(move |event, _target, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(UserEvent::Exit) => {
                diag("signal received; exiting");
                *control_flow = ControlFlow::Exit;
            }
            Event::LoopDestroyed => {
                // Drop the webview and every in-memory value before the process ends.
                drop(app.take());
                diag("exit");
            }
            _ => {}
        }
    });
}
