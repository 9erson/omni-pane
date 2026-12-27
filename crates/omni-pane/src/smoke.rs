//! A launch check for packages: `OMNI_PANE_SMOKE=1 omni-pane` starts the app
//! with a temporary data folder, opens one window, draws it, loads the bundled
//! PDF library, says so and exits with 0. Anything else exits with 1, so a
//! build can be told to start before it is published.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use gpui::AsyncApp;

const SWITCH: &str = "OMNI_PANE_SMOKE";
/// Software rendering on a busy machine needs a while.
const LIMIT: Duration = Duration::from_secs(90);

/// The data folder of this check, which nothing else ever reads.
static FOLDER: OnceLock<PathBuf> = OnceLock::new();

/// Turn the check on if it was asked for. Call before anything touches the
/// data folder.
pub(crate) fn begin() {
    if std::env::var_os(SWITCH).is_none_or(|value| value.is_empty() || value == "0") {
        return;
    }
    let folder = std::env::temp_dir().join(format!("omni-pane-smoke-{}", std::process::id()));
    if let Err(error) = std::fs::create_dir(&folder) {
        fail(&format!("cannot make a temporary data folder: {error}"));
    }
    println!(
        "smoke: Omni Pane {} started with data in {}",
        env!("CARGO_PKG_VERSION"),
        folder.display()
    );
    let _ = FOLDER.set(folder);
    // A crash while starting must not leave a window waiting for someone.
    let earlier = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        earlier(info);
        fail("the app panicked");
    }));
    std::thread::spawn(|| {
        std::thread::sleep(LIMIT);
        fail("no window was drawn in time");
    });
}

/// The folder the app keeps its data in during the check.
pub(crate) fn folder() -> Option<PathBuf> {
    FOLDER.get().cloned()
}

/// Finish the check once the first window should be open. Does nothing in an
/// ordinary run.
pub(crate) async fn finish(cx: &mut AsyncApp) {
    if folder().is_none() {
        return;
    }
    match check(cx).await {
        Ok(()) => end(0),
        Err(reason) => fail(&reason),
    }
}

async fn check(cx: &mut AsyncApp) -> Result<(), String> {
    let windows = cx.update(|cx| cx.windows());
    let [window] = windows.as_slice() else {
        return Err(format!("{} windows are open instead of one", windows.len()));
    };
    let (drawn, frame) = futures::channel::oneshot::channel();
    window
        .update(cx, |_, window, _| {
            window.on_next_frame(move |_, _| {
                let _ = drawn.send(());
            });
            window.refresh();
        })
        .map_err(|error| format!("the window is gone: {error}"))?;
    frame.await.map_err(|_| "the window was not drawn")?;
    println!("smoke: one window drawn");
    let library = crate::pdf::load_bundled_library()?;
    println!("smoke: loaded {}", library.display());
    Ok(())
}

fn fail(reason: &str) -> ! {
    eprintln!("smoke: FAILED, {reason}");
    end(1)
}

fn end(code: i32) -> ! {
    if let Some(folder) = FOLDER.get() {
        let _ = std::fs::remove_dir_all(folder);
    }
    if code == 0 {
        println!("smoke: passed");
    }
    std::process::exit(code)
}
