use std::{
    fs::File,
    io,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    sync::Arc,
};

use alacritty_terminal::{
    Term,
    event::{Event, EventListener, WindowSize},
    event_loop::{EventLoop, EventLoopSender, Msg},
    grid::Dimensions,
    sync::FairMutex,
    term::{Config, Osc52},
    tty,
};
use smol::channel::{self, Receiver, Sender};

#[derive(Clone)]
pub(super) struct Listener(Sender<Event>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        match event {
            Event::Wakeup if !self.0.is_empty() => return,
            Event::Wakeup
            | Event::Title(_)
            | Event::ResetTitle
            | Event::PtyWrite(_)
            | Event::TextAreaSizeRequest(_)
            | Event::ColorRequest(..)
            | Event::ChildExit(_)
            | Event::Exit => {}
            _ => return,
        }
        let _ = self.0.try_send(event);
    }
}

#[derive(Clone, Copy)]
pub(super) struct Size(pub WindowSize);

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }
    fn screen_lines(&self) -> usize {
        self.0.num_lines.into()
    }
    fn columns(&self) -> usize {
        self.0.num_cols.into()
    }
}

pub(super) struct Session {
    pub grid: Arc<FairMutex<Term<Listener>>>,
    sender: EventLoopSender,
    pid: libc::pid_t,
    master: File,
}

impl Session {
    pub fn start(cwd: &Path, shell: &str, size: Size) -> io::Result<(Self, Receiver<Event>)> {
        // Alacritty silently ignores a failed chdir. Avoid launching in the app directory.
        if !cwd.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("Directory unavailable: {}", cwd.display()),
            ));
        }
        let options = tty::Options {
            shell: Some(tty::Shell::new(shell.to_owned(), vec!["-l".into()])),
            working_directory: Some(cwd.to_owned()),
            env: [
                ("TERM".into(), "xterm-256color".into()),
                ("COLORTERM".into(), "truecolor".into()),
                ("TERM_PROGRAM".into(), "Omni Pane".into()),
            ]
            .into(),
            ..Default::default()
        };
        let pty = tty::new(&options, size.0, 0)?;
        let pid = pty.child().id() as libc::pid_t;
        let master = pty.file().try_clone()?;
        let (tx, rx) = channel::unbounded();
        let listener = Listener(tx);
        let config = Config {
            scrolling_history: 10_000,
            osc52: Osc52::Disabled,
            ..Default::default()
        };
        let grid = Arc::new(FairMutex::new(Term::new(config, &size, listener.clone())));
        let io = EventLoop::new(grid.clone(), listener, pty, true, false)?;
        let sender = io.channel();
        io.spawn();
        Ok((
            Self {
                grid,
                sender,
                pid,
                master,
            },
            rx,
        ))
    }

    pub fn write(&self, text: String) {
        let _ = self.sender.send(Msg::Input(text.into_bytes().into()));
    }

    pub fn resize(&self, size: Size) {
        self.grid.lock().resize(size);
        let _ = self.sender.send(Msg::Resize(size.0));
    }

    pub(super) fn pid(&self) -> libc::pid_t {
        self.pid
    }
    pub fn busy(&self) -> bool {
        // SAFETY: self retains this descriptor until after the call.
        let foreground = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        foreground > 0 && foreground != self.pid
    }

    #[cfg(target_os = "macos")]
    pub fn cwd(&self) -> Option<PathBuf> {
        use std::{ffi::OsStr, mem, os::unix::ffi::OsStrExt};
        let mut info = mem::MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();
        let size = mem::size_of_val(&info) as i32;
        // SAFETY: the kernel writes at most size bytes into a proc_vnodepathinfo.
        // Read the fixed-size path only after a complete result.
        let bytes = unsafe {
            libc::proc_pidinfo(
                self.pid,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if bytes != size {
            return None;
        }
        let info = unsafe { info.assume_init() };
        let path: Vec<_> = info
            .pvi_cdir
            .vip_path
            .into_iter()
            .flatten()
            .take_while(|c| *c != 0)
            .map(|c| c as u8)
            .collect();
        (!path.is_empty()).then(|| PathBuf::from(OsStr::from_bytes(&path)))
    }

    #[cfg(not(target_os = "macos"))]
    pub fn cwd(&self) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/{}/cwd", self.pid)).ok()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // The I/O thread drops the PTY, sends SIGHUP and reaps the shell.
        let _ = self.sender.send(Msg::Shutdown);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn real_pty_resizes_tracks_cwd_and_exits() {
        let size = Size(WindowSize {
            num_lines: 24,
            num_cols: 80,
            cell_width: 8,
            cell_height: 18,
        });
        let (session, events) = Session::start(Path::new("/tmp"), "/bin/sh", size).unwrap();
        let resized = Size(WindowSize {
            num_lines: 31,
            num_cols: 93,
            ..size.0
        });
        session.resize(resized);
        session.write("cd / && stty size && sleep 0.5; exit 17\r".into());
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut cwd_changed = false;
        let mut busy = false;
        loop {
            cwd_changed |= session.cwd().as_deref() == Some(Path::new("/"));
            busy |= session.busy();
            if let Ok(Event::ChildExit(status)) = events.try_recv() {
                assert_eq!(status.code(), Some(17));
                break;
            }
            assert!(Instant::now() < deadline, "shell did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
        let grid = session.grid.lock();
        let text: String = grid
            .renderable_content()
            .display_iter
            .map(|item| item.c)
            .collect();
        assert!(text.contains("31 93"), "{text}");
        assert!(cwd_changed);
        assert!(busy);
    }

    /// Prior art for Run Python Script command delivery: the seed built by
    /// `omni_core::python_run::build_python_command` is typed into the running
    /// PTY as shell input and executes against the script in the tab's cwd.
    #[test]
    fn seeded_python_command_runs_through_the_pty() {
        let root = std::env::temp_dir().join(format!("omni-pane-seed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("temp root");
        let script = root.join("seed_check.py");
        std::fs::write(&script, "print('OMNI_SEED_OK')\n").expect("script");

        let resolved = omni_core::python_run::resolve_python(&script);
        let command = omni_core::python_run::build_python_command(
            &resolved.interpreter,
            &script.to_string_lossy(),
        );
        assert!(command.ends_with('\n'));

        let size = Size(WindowSize {
            num_lines: 24,
            num_cols: 80,
            cell_width: 8,
            cell_height: 18,
        });
        let (session, _events) = Session::start(&root, "/bin/sh", size).unwrap();
        session.write(command);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut seen = false;
        while Instant::now() < deadline {
            let grid = session.grid.lock();
            let text: String = grid
                .renderable_content()
                .display_iter
                .map(|item| item.c)
                .collect();
            if text.contains("OMNI_SEED_OK") {
                seen = true;
                break;
            }
            drop(grid);
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = std::fs::remove_dir_all(&root);
        assert!(seen, "seeded command output never appeared");
    }

    /// The single-line status-report seed (as composed by
    /// `commands::run_seed_command`) must survive an interactive `input()`:
    /// the answer typed by the user reaches the script and the status report
    /// prints only after the script exits — never stealing the answer slot.
    #[test]
    fn single_line_seed_keeps_input_and_reports_status() {
        let root = std::env::temp_dir().join(format!("omni-pane-seed-in-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("temp root");
        let script = root.join("ask.py");
        std::fs::write(&script, "print(input('name: '))\n").expect("script");

        let seed = "'python3' '{}'; printf '[exit status: %s]\\n' \"$?\"\n"
            .replace("{}", &script.to_string_lossy());
        let size = Size(WindowSize {
            num_lines: 24,
            num_cols: 80,
            cell_width: 8,
            cell_height: 18,
        });
        let (session, _events) = Session::start(&root, "/bin/sh", size).unwrap();
        session.write(seed);
        // The user's typed answer arrives after the prompt is up.
        std::thread::sleep(Duration::from_millis(1500));
        session.write("Gerson\r".into());
        let seen = wait_for_text(&session, &["Gerson", "[exit status: 0]"], 10);
        let _ = std::fs::remove_dir_all(&root);
        assert!(seen, "interactive answer or status report never appeared");
    }

    /// Ctrl+C (0x03 on the PTY, exactly what the terminal's key handler
    /// writes) interrupts the running script and the same-line status report
    /// still prints, with the interrupted exit status.
    #[test]
    fn ctrl_c_interrupts_the_run_and_reports_status() {
        let root = std::env::temp_dir().join(format!("omni-pane-seed-cc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("temp root");
        let script = root.join("loop.py");
        std::fs::write(
            &script,
            "import time\nwhile True:\n    print('tick', flush=True)\n    time.sleep(1)\n",
        )
        .expect("script");

        let seed = "'python3' '{}'; printf '[exit status: %s]\\n' \"$?\"\n"
            .replace("{}", &script.to_string_lossy());
        let size = Size(WindowSize {
            num_lines: 24,
            num_cols: 80,
            cell_width: 8,
            cell_height: 18,
        });
        let (session, _events) = Session::start(&root, "/bin/sh", size).unwrap();
        session.write(seed);
        let _ = wait_for_text(&session, &["tick"], 10);
        session.write("\u{3}".into());
        let seen = wait_for_text(&session, &["[exit status: 130]"], 10);
        let _ = std::fs::remove_dir_all(&root);
        assert!(seen, "interrupted run never reported its exit status");
    }

    /// Poll the rendered grid until every marker appears, or give up.
    fn wait_for_text(session: &Session, markers: &[&str], secs: u64) -> bool {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline {
            let grid = session.grid.lock();
            let text: String = grid
                .renderable_content()
                .display_iter
                .map(|item| item.c)
                .collect();
            drop(grid);
            if markers.iter().all(|m| text.contains(m)) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }
}
