//! Crab Studio's native window: `ClaudeCrab.exe --studio <url>` hosts the Studio page in its own window
//! (tao + wry, the system WebView), no browser. External links open in Chrome.

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::window::WindowBuilder;
use wry::{NewWindowResponse, WebViewBuilder};

fn open_in_chrome(url: &str) {
    if url.starts_with("http://") || url.starts_with("https://") {
        let _ = std::process::Command::new("cmd").args(["/c", "start", "", "chrome.exe", url]).spawn();
    }
}

pub fn run(url: &str) {
    let home = url.to_string();
    let event_loop = EventLoop::new();
    let window = match WindowBuilder::new()
        .with_title("Crab Studio")
        .with_inner_size(LogicalSize::new(1180.0, 820.0))
        .build(&event_loop) { Ok(w) => w, Err(_) => return };
    let local = home.clone();
    let data = crate::data_path("studio").join("webview");
    let mut ctx = wry::WebContext::new(Some(data));
    let webview = WebViewBuilder::new_with_web_context(&mut ctx)
        .with_url(url)
        // Stay on Studio; anything else goes to Chrome.
        .with_navigation_handler(move |u| { if u.starts_with(&local) || u.starts_with("about:") { true } else { open_in_chrome(&u); false } })
        .with_new_window_req_handler(|u, _| { open_in_chrome(&u); NewWindowResponse::Deny })
        .build(&window);
    let Ok(_webview) = webview else { return };
    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        if let Event::WindowEvent { event: WindowEvent::CloseRequested, .. } = event { *flow = ControlFlow::Exit }
    });
}
