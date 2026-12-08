//! Explicit opt-in window for one already-approved, display-only frame.
//! The same pane can be mounted in a caller-owned native Projects window.
use std::io;

use clap::Parser;
use gpui::{App, AppContext, Application, Bounds, WindowBounds, WindowOptions, px, size};

#[path = "../src/copied_project_workspace.rs"]
mod copied_project_workspace;
use copied_project_workspace::{CopiedWorkspace, CopiedWorkspaceInput};

#[derive(Parser)]
#[command(about = "Browse titles in one verified read-only original project catalog from stdin")]
struct Args {
    /// Independently approved original project ID.
    #[arg(long)]
    project_id: String,
    /// Read a bundle instead of a standalone catalog.
    #[arg(long, requires = "approved_thread_id")]
    bundle: bool,
    /// Separately approved transcript IDs in wire order (1 to 4 with --bundle).
    #[arg(long, requires = "bundle")]
    approved_thread_id: Vec<String>,
    /// Do not open a window; verify scoped navigation.
    #[arg(long)]
    headless: bool,
}

fn main() -> Result<(), &'static str> {
    let args = Args::parse();
    let reader = io::stdin();
    if io::IsTerminal::is_terminal(&reader) {
        return Err("Provide one approved catalog frame through stdin.");
    }
    let mut input = if args.bundle {
        CopiedWorkspaceInput::read_approved_bundle(
            reader.lock(),
            &args.project_id,
            &args.approved_thread_id,
        )?
    } else {
        CopiedWorkspaceInput::read_catalog(reader.lock(), &args.project_id)?
    };
    if args.headless {
        input.check()?;
        if args.bundle {
            println!("Native copied project bundle verified scoped saved text navigation.");
        } else {
            println!("Native copied project catalog verified exact saved-thread navigation.");
        }
        return Ok(());
    }

    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(940.), px(620.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        };
        if cx
            .open_window(options, move |window, cx| {
                cx.new(|cx| {
                    let pane = CopiedWorkspace::new(input, cx);
                    pane.focus(window);
                    pane
                })
            })
            .is_err()
        {
            eprintln!("Could not open the read-only navigation window.");
            cx.quit();
        } else {
            cx.activate(true);
        }
    });
    Ok(())
}
