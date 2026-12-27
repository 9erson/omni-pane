#[cfg(unix)]
use std::{cell::Cell, fs::File, os::fd::AsRawFd};
use std::{
    io,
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
    pid: u32,
    #[cfg(unix)]
    master: File,
    /// The shell was seen waiting in its own line editor, so a terminal in
    /// line mode means it is running something. Shells without a line editor
    /// (dash, plain ksh) never set this.
    #[cfg(unix)]
    edits_lines: Cell<bool>,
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
        let shell = super::shell::command(shell);
        let options = tty::Options {
            shell: Some(tty::Shell::new(shell.program, shell.args)),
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
        #[cfg(unix)]
        let (pid, master) = (pty.child().id(), pty.file().try_clone()?);
        #[cfg(windows)]
        let pid = pty.child_watcher().pid().map_or(0, |pid| pid.get());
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
                #[cfg(unix)]
                master,
                #[cfg(unix)]
                edits_lines: Cell::new(false),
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

    pub(super) fn pid(&self) -> u32 {
        self.pid
    }
    /// Whether closing would interrupt something. A command the shell started
    /// holds the terminal's foreground, but a loop or builtin runs in the
    /// shell itself, and between its short-lived children nothing else is
    /// there to see. Shells with a line editor turn the terminal's line mode
    /// off to edit at the prompt and back on to run what was entered.
    ///
    /// Call regularly: it also learns whether this shell edits lines.
    #[cfg(unix)]
    pub fn busy(&self) -> bool {
        // SAFETY: self retains this descriptor until after the call.
        let foreground = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        if foreground <= 0 {
            return false;
        }
        if u32::try_from(foreground) != Ok(self.pid) {
            return true;
        }
        match self.line_mode() {
            Some(true) => self.edits_lines.get(),
            Some(false) => {
                self.edits_lines.set(true);
                false
            }
            None => false,
        }
    }

    /// Whether closing would interrupt a program the shell started. What the
    /// shell runs itself, such as a loop, cannot be told from its prompt.
    #[cfg(windows)]
    pub fn busy(&self) -> bool {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        };
        // SAFETY: the handle is checked and closed, and the entry is a live
        // local that states its own size.
        unsafe {
            let all = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if all == INVALID_HANDLE_VALUE {
                return false;
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            let mut found = Process32FirstW(all, &mut entry) != 0;
            while found && entry.th32ParentProcessID != self.pid {
                found = Process32NextW(all, &mut entry) != 0;
            }
            CloseHandle(all);
            found
        }
    }

    /// Whether the terminal hands over input a line at a time.
    #[cfg(unix)]
    fn line_mode(&self) -> Option<bool> {
        let mut modes = std::mem::MaybeUninit::<libc::termios>::uninit();
        // SAFETY: self retains the descriptor, and `modes` is read only when
        // the call reports that it filled it.
        unsafe {
            (libc::tcgetattr(self.master.as_raw_fd(), modes.as_mut_ptr()) == 0)
                .then(|| modes.assume_init().c_lflag & libc::ICANON != 0)
        }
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
                self.pid as libc::pid_t,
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

    /// Windows does not say; the tab keeps the folder it started in.
    #[cfg(windows)]
    pub fn cwd(&self) -> Option<PathBuf> {
        None
    }

    #[cfg(target_os = "linux")]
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

    /// A loop's children come and go, and the shell holds the foreground
    /// between them.
    #[cfg(unix)]
    #[test]
    fn a_shell_loop_is_busy_and_an_idle_prompt_is_not() {
        for shell in ["/bin/zsh", "/bin/bash"] {
            let size = Size(WindowSize {
                num_lines: 24,
                num_cols: 80,
                cell_width: 8,
                cell_height: 18,
            });
            let (session, _events) = Session::start(Path::new("/tmp"), shell, size).unwrap();
            let wait = |what: &str, done: &dyn Fn() -> bool| {
                let deadline = Instant::now() + Duration::from_secs(10);
                while !done() {
                    assert!(Instant::now() < deadline, "{shell}: {what}");
                    std::thread::sleep(Duration::from_millis(10));
                }
            };
            let steady = |busy: bool| {
                (0..100).all(|_| {
                    std::thread::sleep(Duration::from_millis(2));
                    session.busy() == busy
                })
            };
            wait("no idle prompt", &|| {
                session.busy();
                session.edits_lines.get() && steady(false)
            });
            session.write("while true; do date; done\r".into());
            wait("the loop never looked busy", &|| steady(true));
            // bash drops a Ctrl-C that lands as a child is already exiting.
            wait("the prompt still looks busy", &|| {
                session.write("\x03".into());
                steady(false)
            });
            // A loop of builtins alone starts no process at all.
            session.write("while true; do :; done\r".into());
            wait("the builtin loop never looked busy", &|| steady(true));
        }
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
