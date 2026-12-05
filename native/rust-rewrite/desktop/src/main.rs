mod composer;
mod thread;

use std::{net::SocketAddr, time::Duration};

use clap::Parser;
use gpui::{
    App, Application, Bounds, Context, Entity, ScrollHandle, Window, WindowBounds, WindowOptions,
    div, prelude::*, px, rgb, size,
};
use t3_native_protocol::{ENVIRONMENT_PATH, EnvironmentDescriptor};

#[derive(Parser)]
#[command(version, about = "Experimental GPUI client for the T3 Rust server")]
struct Args {
    #[arg(long, default_value = "127.0.0.1:43831", value_parser = loopback)]
    server: SocketAddr,
    /// Load the synthetic test transcript in the native window.
    #[arg(long, conflicts_with = "print_test_thread")]
    test_thread: bool,
    /// Exercise the same test transcript client without starting GPUI.
    #[arg(long)]
    print_test_thread: bool,
    /// Send synthetic plain text before printing the updated transcript.
    #[arg(long, requires = "print_test_thread")]
    send_test_message: Option<String>,
}

fn loopback(raw: &str) -> Result<SocketAddr, String> {
    let addr: SocketAddr = raw
        .parse()
        .map_err(|e: std::net::AddrParseError| e.to_string())?;
    if addr.ip().is_loopback() && addr.port() != 0 {
        Ok(addr)
    } else {
        Err("use a loopback socket with a nonzero port".into())
    }
}

#[derive(Default)]
enum Connection {
    #[default]
    Connecting,
    Online(EnvironmentDescriptor),
    Offline,
}

struct Preview {
    server: SocketAddr,
    connection: Connection,
    test_thread: TestThread,
    composer: Entity<composer::Composer>,
    transcript_scroll: ScrollHandle,
    pending: Option<thread::Draft>,
    sending: bool,
    send_error: Option<&'static str>,
}

enum TestThread {
    Disabled,
    Loading,
    Ready(thread::Session, thread::Transcript),
    Unavailable(&'static str),
}

fn test_session(server: SocketAddr) -> Result<thread::Session, &'static str> {
    let nonce = std::env::var("T3_NATIVE_DESKTOP_BOOTSTRAP")
        .map_err(|_| "Set a fresh test bootstrap credential before opening the preview.")?;
    thread::Session::login(server, &nonce)
}

impl Preview {
    fn load_test_thread(&mut self, cx: &mut Context<Self>) {
        self.test_thread = TestThread::Loading;
        let server = self.server;
        let request = cx.background_executor().spawn(async move {
            let session = test_session(server)?;
            let snapshot = session.transcript()?;
            Ok((session, snapshot))
        });
        cx.spawn(async move |view, cx| {
            let result = request.await;
            let _ = view.update(cx, |view, cx| {
                view.test_thread = match result {
                    Ok((session, snapshot)) => {
                        view.transcript_scroll.scroll_to_bottom();
                        TestThread::Ready(session, snapshot)
                    }
                    Err(error) => TestThread::Unavailable(error),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn send_draft(&mut self, cx: &mut Context<Self>) {
        let TestThread::Ready(session, _) = &self.test_thread else {
            return;
        };
        if self.sending || !session.can_send() || !self.composer.read(cx).can_send() {
            return;
        }
        let text = self.composer.read(cx).draft();
        let draft = match self.pending.take() {
            Some(draft) if draft.text == text => draft,
            _ => match thread::Draft::new(text.to_owned()) {
                Ok(draft) => draft,
                Err(error) => {
                    self.send_error = Some(error);
                    cx.notify();
                    return;
                }
            },
        };
        self.pending = Some(draft.clone());
        self.sending = true;
        self.send_error = None;
        self.composer
            .update(cx, |input, cx| input.set_pending(true, false, cx));
        let session = session.clone();
        let request = cx
            .background_executor()
            .spawn(async move { session.send_and_read(&draft) });
        cx.notify();
        cx.spawn(async move |view, cx| {
            let response = request.await;
            let _ = view.update(cx, |view, cx| {
                let success = response.is_ok();
                match response {
                    Ok(transcript) => {
                        if let TestThread::Ready(_, current) = &mut view.test_thread {
                            *current = transcript;
                            view.transcript_scroll.scroll_to_bottom();
                        }
                        view.pending = None;
                    }
                    Err(error) => view.send_error = Some(error),
                }
                view.sending = false;
                view.composer
                    .update(cx, |input, cx| input.set_pending(false, success, cx));
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.connection = Connection::Connecting;
        cx.notify();
        let server = self.server;
        let probe = cx
            .background_executor()
            .spawn(async move { read_environment(server) });
        cx.spawn(async move |view, cx| {
            let connection = match probe.await {
                Ok(descriptor) => Connection::Online(descriptor),
                Err(error) => {
                    eprintln!("Environment check failed: {error}");
                    Connection::Offline
                }
            };
            let _ = view.update(cx, |view, cx| {
                view.connection = connection;
                cx.notify();
            });
        })
        .detach();
    }
}

fn read_environment(server: SocketAddr) -> Result<EnvironmentDescriptor, ureq::Error> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(3)))
        .build()
        .into();
    agent
        .get(&format!("http://{server}{ENVIRONMENT_PATH}"))
        .call()?
        .body_mut()
        .with_config()
        .limit(64 * 1024)
        .read_json()
}

impl Render for Preview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (status, color, detail) = match &self.connection {
            Connection::Connecting => (
                "Checking server",
                0xfacc15,
                "Connecting to the loopback server.".into(),
            ),
            Connection::Online(env) => (
                "Server reachable",
                0x86efac,
                format!(
                    "{} · {} / {} · {}",
                    env.label, env.platform.os, env.platform.arch, env.server_version
                ),
            ),
            Connection::Offline => (
                "Server unavailable",
                0xfca5a5,
                "Start t3-native-server, then try again.".into(),
            ),
        };
        let thread_panel = match &self.test_thread {
            TestThread::Disabled => div()
                .child("Connection preview only. Agent sessions are not wired up.")
                .into_any_element(),
            TestThread::Loading => div().child("Loading test transcript…").into_any_element(),
            TestThread::Unavailable(error) => div().child(*error).into_any_element(),
            TestThread::Ready(session, thread) => div()
                .id("synthetic-thread")
                .overflow_y_scroll()
                .track_scroll(&self.transcript_scroll)
                .flex_1()
                .min_h_0()
                .bg(rgb(0x1b2430))
                .rounded_lg()
                .p_4()
                .child(div().text_xl().child(thread.title.clone()))
                .child(div().text_sm().mb_4().child(if session.can_send() {
                    "Synthetic chat. Test replies only, no provider is running."
                } else {
                    "Read-only synthetic transcript. No provider is running."
                }))
                .children(thread.messages.iter().cloned().map(|message| {
                    div()
                        .my_2()
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(0x9faec2))
                                .child(message.author),
                        )
                        .child(message.text)
                }))
                .into_any_element(),
        };
        let composer_panel = match &self.test_thread {
            TestThread::Ready(session, _) if session.can_send() => {
                let enabled = !self.sending && self.composer.read(cx).can_send();
                Some(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .items_center()
                                .child(self.composer.clone())
                                .child(
                                    div()
                                        .id("send-test-message")
                                        .px_4()
                                        .py_2()
                                        .rounded_md()
                                        .bg(rgb(if enabled { 0x325d91 } else { 0x26394e }))
                                        .text_color(rgb(if enabled { 0xe7edf7 } else { 0x9faec2 }))
                                        .on_click(cx.listener(|view, _, _, cx| view.send_draft(cx)))
                                        .child(if self.sending { "Sending…" } else { "Send" }),
                                ),
                        )
                        .children(
                            self.send_error.map(|error| {
                                div().text_sm().text_color(rgb(0xfca5a5)).child(error)
                            }),
                        ),
                )
            }
            _ => None,
        };
        let can_refresh = !matches!(self.connection, Connection::Connecting);
        div()
            .size_full()
            .bg(rgb(0x11151c))
            .text_color(rgb(0xe7edf7))
            .flex()
            .flex_col()
            .gap_4()
            .p_8()
            .child(div().text_xl().child("T3 Rust Preview"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .rounded_lg()
                    .p_4()
                    .bg(rgb(0x1b2430))
                    .child(div().text_color(rgb(color)).child(status))
                    .child(detail)
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(0x9faec2))
                            .child(format!("http://{}", self.server)),
                    ),
            )
            .child(
                div()
                    .id("refresh")
                    .px_4()
                    .py_2()
                    .rounded_md()
                    .bg(rgb(0x26394e))
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if can_refresh && !matches!(view.connection, Connection::Connecting) {
                            view.refresh(cx);
                        }
                    }))
                    .child("Refresh connection"),
            )
            .child(thread_panel)
            .children(composer_panel)
    }
}

fn main() {
    let args = Args::parse();
    if args.print_test_thread {
        let transcript =
            test_session(args.server).and_then(|session| match args.send_test_message {
                Some(text) => session.send_and_read(&thread::Draft::new(text)?),
                None => session.transcript(),
            });
        match transcript {
            Ok(transcript) => {
                println!("{}", transcript.title);
                for message in transcript.messages {
                    println!("{}", message.text);
                }
                return;
            }
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
    }
    Application::new().run(move |cx: &mut App| {
        composer::bind(cx);
        let bounds = Bounds::centered(
            None,
            size(px(580.), px(if args.test_thread { 520. } else { 330. })),
            cx,
        );
        let result = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| {
                cx.new(|cx| {
                    let composer = cx.new(composer::Composer::new);
                    cx.observe(&composer, |_, _, cx| cx.notify()).detach();
                    cx.subscribe(
                        &composer,
                        |view: &mut Preview, _, _: &composer::SendRequested, cx| {
                            view.send_draft(cx);
                        },
                    )
                    .detach();
                    let mut view = Preview {
                        server: args.server,
                        connection: Connection::default(),
                        test_thread: TestThread::Disabled,
                        composer,
                        transcript_scroll: ScrollHandle::new(),
                        pending: None,
                        sending: false,
                        send_error: None,
                    };
                    view.refresh(cx);
                    if args.test_thread {
                        view.load_test_thread(cx);
                    }
                    view
                })
            },
        );
        match result {
            Ok(_) => cx.activate(true),
            Err(error) => {
                eprintln!("Could not open preview window: {error}");
                cx.quit();
            }
        }
    });
}
