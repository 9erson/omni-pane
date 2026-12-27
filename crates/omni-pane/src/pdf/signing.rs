//! Sign PDF with Certificate (#598): sign the file on disk with a PKCS#12
//! file or a Keychain identity as an incremental update. The passphrase
//! lives only in its masked field and the one signing task; nothing here is
//! stored or logged. The network is used only for a timestamp authority the
//! user typed in for this signature.
use super::*;
use gpui::PathPromptOptions;
use gpui_component::input::Escape;
use omni_core::pdf_export::publish_copy;
use omni_core::pdf_signing::{Pkcs12Signer, SignOptions, Signer, VisibleSignature, sign};
use std::io::{Read, Write};
use std::time::SystemTime;

const MAX_PDF_BYTES: u64 = 128 * 1024 * 1024;
const MAX_CERTIFICATE_BYTES: u64 = 1024 * 1024;

const CORNERS: [(&str, (f64, f64)); 4] = [
    ("Bottom right", (0.56, 0.87)),
    ("Bottom left", (0.04, 0.87)),
    ("Top right", (0.56, 0.03)),
    ("Top left", (0.04, 0.03)),
];

/// Where the private key comes from.
enum Identity {
    File { path: PathBuf, passphrase: String },
    Keychain(keychain::Identity),
}

impl Identity {
    fn open(self) -> Result<Box<dyn Signer>, String> {
        match self {
            Self::File { path, passphrase } => {
                let mut data = Vec::new();
                fs::File::open(&path)
                    .and_then(|f| f.take(MAX_CERTIFICATE_BYTES + 1).read_to_end(&mut data))
                    .map_err(|_| "Cannot read the certificate file".to_owned())?;
                if data.len() as u64 > MAX_CERTIFICATE_BYTES {
                    return Err("That is too large to be a certificate file".into());
                }
                Ok(Box::new(Pkcs12Signer::open(&data, &passphrase)?))
            }
            Self::Keychain(identity) => Ok(Box::new(identity.signer()?)),
        }
    }
}

/// POST a timestamp request with `curl`. The request holds only a hash of
/// the signature.
pub(super) fn post_timestamp(url: &str, request: &[u8]) -> Result<Vec<u8>, String> {
    let failed = || "The timestamp authority could not be reached".to_owned();
    let mut child = std::process::Command::new(if cfg!(windows) {
        r"C:\Windows\System32\curl.exe"
    } else {
        "/usr/bin/curl"
    })
    .args(["--disable", "--silent", "--fail", "--max-time", "30"])
    .args(["--max-filesize", "1048576", "--proto", "=http,https"])
    .args(["--header", "Content-Type: application/timestamp-query"])
    .args(["--data-binary", "@-", "--"])
    .arg(url)
    .stdin(std::process::Stdio::piped())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::null())
    .spawn()
    .map_err(|_| failed())?;
    child
        .stdin
        .take()
        .ok_or_else(failed)?
        .write_all(request)
        .map_err(|_| failed())?;
    let output = child.wait_with_output().map_err(|_| failed())?;
    output
        .status
        .success()
        .then_some(output.stdout)
        .ok_or_else(failed)
}

struct SignJob {
    path: PathBuf,
    expected: Stamp,
    copy: bool,
    identity: Identity,
    options: SignOptions,
    tsa: Option<String>,
}

impl SignJob {
    /// The file written, and its stamp.
    fn run(self) -> Result<(PathBuf, Stamp), SaveFailure> {
        let check = || {
            crate::file_watch::check_save_conflict(&self.path, Some(self.expected))
                .map_err(SaveFailure::Conflict)
        };
        check()?;
        if self.expected.len > MAX_PDF_BYTES {
            return Err(SaveFailure::refused(
                "PDF exceeds the 128 MiB signing limit",
            ));
        }
        let input = fs::read(&self.path).map_err(|_| SaveFailure::failed("Cannot read the PDF"))?;
        let signer = self.identity.open().map_err(SaveFailure::Refused)?;
        let url = self.tsa;
        let post = |request: &[u8]| post_timestamp(url.as_deref().unwrap_or_default(), request);
        let tsa = url
            .is_some()
            .then_some(&post as &omni_core::pdf_signing::Transport<'_>);
        let signed =
            sign(&input, signer.as_ref(), &self.options, tsa).map_err(SaveFailure::Failed)?;
        // `input` was read after the first check: only the version that was
        // reviewed is ever signed, in place or into a copy.
        check()?;
        if !self.copy {
            let stamp = crate::save_flow::publish(&self.path, &signed, Some(self.expected), None)?;
            return Ok((self.path, stamp));
        }
        let stem = self
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| SaveFailure::failed("Missing file name"))?;
        let copy = publish_copy(
            &self.path.with_file_name(format!("{stem}-signed.pdf")),
            |file| file.write_all(&signed).map_err(|e| e.to_string()),
        )
        .map_err(SaveFailure::Failed)?;
        let stamp = Stamp::read(&copy);
        Ok((copy, stamp))
    }
}

pub(super) struct SignPanel {
    pub(super) file: Option<PathBuf>,
    /// Loaded only when the user asks for Keychain identities.
    identities: Option<Vec<keychain::Identity>>,
    chosen: Option<usize>,
    pub(super) passphrase: Entity<InputState>,
    pub(super) reason: Entity<InputState>,
    pub(super) location: Entity<InputState>,
    pub(super) page: Entity<InputState>,
    pub(super) tsa: Entity<InputState>,
    corner: usize,
    read_only: bool,
    pub(super) error: Option<String>,
}

impl PdfView {
    fn signing_blocker(&self) -> Option<&'static str> {
        if self.session.doc().is_none() {
            Some("Wait for an unlocked PDF to finish loading")
        } else if self.info.protected {
            Some("Remove password protection before signing (Unlock PDF…)")
        } else if self.is_dirty() || self.session.is_busy() || self.is_saving() {
            Some("Save or revert your edits before signing")
        } else {
            None
        }
    }

    pub(super) fn open_sign_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reason) = self.signing_blocker() {
            self.edit_status = Some(reason.into());
            cx.notify();
            return;
        }
        self.close_search(window, cx);
        let mut field = |placeholder: &'static str, masked: bool| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .masked(masked)
            })
        };
        let panel = SignPanel {
            file: None,
            identities: None,
            chosen: None,
            passphrase: field("Passphrase", true),
            reason: field("Optional", false),
            location: field("Optional", false),
            page: field("Blank for an invisible signature", false),
            tsa: field("Blank to stay offline", false),
            corner: 0,
            read_only: super::permissions::is_read_only_path(&self.path),
            error: None,
        };
        window.focus(&self.shell.focus, cx);
        self.sign_panel = Some(panel);
        cx.notify();
    }

    pub(super) fn close_sign_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_saving() {
            return;
        }
        self.sign_panel = None;
        self.rejoin_disk(window, cx);
        window.focus(&self.shell.focus, cx);
        cx.notify();
    }

    fn choose_certificate(&mut self, cx: &mut Context<Self>) {
        let paths = crate::file_dialog::paths(
            cx,
            PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("Choose Certificate".into()),
            },
        );
        cx.spawn(async move |weak, cx| {
            let Ok(Ok(Some(mut paths))) = paths.await else {
                return;
            };
            let _ = weak.update(cx, |this, cx| {
                if let Some(panel) = &mut this.sign_panel {
                    panel.file = paths.pop();
                    panel.chosen = None;
                    panel.error = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn list_keychain_identities(&mut self, cx: &mut Context<Self>) {
        let work = cx.background_executor().spawn(async { keychain::list() });
        cx.spawn(async move |weak, cx| {
            let result = work.await;
            let _ = weak.update(cx, |this, cx| {
                let Some(panel) = &mut this.sign_panel else {
                    return;
                };
                match result {
                    Ok(identities) => {
                        panel.error = identities
                            .is_empty()
                            .then(|| "No usable signing identity in the Keychain".into());
                        panel.identities = Some(identities);
                        panel.chosen = None;
                    }
                    Err(reason) => panel.error = Some(reason),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The request the panel describes, or why it is incomplete.
    fn sign_job(&self, copy: bool, cx: &App) -> Result<SignJob, String> {
        let panel = self.sign_panel.as_ref().ok_or("Signing was cancelled")?;
        if let Some(reason) = self.signing_blocker() {
            return Err(reason.into());
        }
        if !copy && panel.read_only {
            return Err("Read-only PDF · sign a copy instead".into());
        }
        let value = |field: &Entity<InputState>| field.read(cx).value().to_string();
        let page = value(&panel.page);
        let visible = match page.trim() {
            "" => None,
            page => {
                let number: u32 = page
                    .parse()
                    .ok()
                    .filter(|n| (1..=self.page_sizes.len() as u32).contains(n))
                    .ok_or_else(|| format!("Enter a page from 1 to {}", self.page_sizes.len()))?;
                let (x, y) = CORNERS[panel.corner].1;
                Some(VisibleSignature {
                    page: number - 1,
                    rect: (x, y, 0.4, 0.1),
                })
            }
        };
        let tsa = value(&panel.tsa).trim().to_owned();
        let tsa = (!tsa.is_empty()).then_some(tsa);
        if tsa
            .as_deref()
            .is_some_and(|url| !url.starts_with("https://") && !url.starts_with("http://"))
        {
            return Err("The timestamp address must start with http:// or https://".into());
        }
        let identity = match panel.chosen.and_then(|i| panel.identities.as_ref()?.get(i)) {
            Some(identity) => Identity::Keychain(identity.clone()),
            None => Identity::File {
                path: panel
                    .file
                    .clone()
                    .ok_or("Choose a certificate file or a Keychain identity")?,
                passphrase: value(&panel.passphrase),
            },
        };
        Ok(SignJob {
            path: self.path.clone(),
            expected: self.info.stamp,
            copy,
            identity,
            options: SignOptions {
                reason: value(&panel.reason).trim().to_owned(),
                location: value(&panel.location).trim().to_owned(),
                visible,
                time: SystemTime::now(),
            },
            tsa,
        })
    }

    pub(super) fn sign_pdf(&mut self, copy: bool, cx: &mut Context<Self>) {
        if self.is_saving() {
            return;
        }
        let job = match self.sign_job(copy, cx) {
            Ok(job) => job,
            Err(reason) => {
                if let Some(panel) = &mut self.sign_panel {
                    panel.error = Some(reason);
                    cx.notify();
                }
                return;
            }
        };
        let task = if copy {
            self.shell.run_copy(
                cx,
                |this| &mut this.shell,
                Self::copy_plan(),
                |cx| {
                    let work = cx.background_executor().spawn(async move { job.run() });
                    Self::place_written(work, cx)
                },
                |this, cx, result| {
                    let path = this.signing_result(result, cx)?;
                    this.in_window(cx, move |this, window, cx| {
                        this.close_sign_panel(window, cx);
                        this.report_signed(&path);
                    });
                    Ok(())
                },
            )
        } else {
            self.shell.run_save_with(
                cx,
                |this| &mut this.shell,
                Self::save_plan(),
                move || job.run(),
                |this, cx, result| {
                    let (path, stamp) = this.signing_result(result, cx)?;
                    this.info.stamp = stamp;
                    this.sign_panel = None;
                    this.in_window(cx, move |this, window, cx| {
                        window.focus(&this.shell.focus, cx);
                        this.reload(window, cx);
                        this.report_signed(&path);
                    });
                    Ok(())
                },
            )
        };
        task.detach();
    }

    /// Shown now, and again after a reload, which clears the status.
    fn report_signed(&mut self, path: &Path) {
        let status = format!("Signed · {}", name(path));
        self.edit_status = Some(status.clone());
        self.reloaded_status = Some(status);
    }

    /// A failure keeps the panel open with its reason.
    fn signing_result<T>(
        &mut self,
        result: Result<T, SaveFailure>,
        cx: &mut Context<Self>,
    ) -> Result<T, String> {
        result.map_err(|failure| {
            let reason = failure.reason();
            match &mut self.sign_panel {
                Some(panel) => panel.error = Some(reason.clone()),
                // The tab moved to another file, which closed the panel.
                None => self.edit_status = Some(reason.clone()),
            }
            cx.notify();
            reason
        })
    }

    pub(super) fn sign_panel_view(&self, panel: &SignPanel, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.is_saving();
        let row = |label: &'static str, content: AnyElement| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .w(px(155.))
                        .child(gpui::Text::new(label.into(), label.into())),
                )
                .child(div().flex_1().min_w_0().child(content))
        };
        let input = |label: &'static str, field: &Entity<InputState>| {
            let input = Input::new(field).aria_label(label).small();
            row(label, input.disabled(busy).into_any_element())
        };
        let file = panel.file.as_deref().map_or("No file chosen".into(), name);
        let mut identities = div().flex().flex_wrap().gap_2().child(
            crate::ui::labeled_button("pdf-sign-keychain", gpui_component::Size::Small)
                .label("Use Keychain…")
                .on_press_unless(
                    busy,
                    cx.listener(|this, _, _, cx| this.list_keychain_identities(cx)),
                ),
        );
        for (i, identity) in panel.identities.iter().flatten().enumerate() {
            let button =
                crate::ui::labeled_button(("pdf-sign-identity", i), gpui_component::Size::Small)
                    .label(identity.label.clone())
                    .toggled(panel.chosen == Some(i))
                    .on_press_unless(
                        busy,
                        cx.listener(move |this, _, _, cx| {
                            if let Some(panel) = &mut this.sign_panel {
                                panel.chosen = Some(i);
                                panel.error = None;
                                cx.notify();
                            }
                        }),
                    );
            identities = identities.child(if panel.chosen == Some(i) {
                button.primary()
            } else {
                button
            });
        }
        let mut corners = div().flex().flex_wrap().gap_2();
        for (i, (label, _)) in CORNERS.into_iter().enumerate() {
            let button =
                crate::ui::labeled_button(("pdf-sign-corner", i), gpui_component::Size::Small)
                    .label(label)
                    .toggled(panel.corner == i)
                    .on_press_unless(
                        busy,
                        cx.listener(move |this, _, _, cx| {
                            if let Some(panel) = &mut this.sign_panel {
                                panel.corner = i;
                                cx.notify();
                            }
                        }),
                    );
            corners = corners.child(if panel.corner == i {
                button.primary()
            } else {
                button
            });
        }
        div()
            .id("pdf-sign")
            .max_h(gpui::relative(0.8))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(cx.theme().popover)
            .text_size(px(13.))
            .on_action(cx.listener(|this, _: &Escape, w, cx| this.close_sign_panel(w, cx)))
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(gpui::text!("Sign PDF with Certificate")),
            )
            .child(row(
                "Certificate file",
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        crate::ui::labeled_button("pdf-sign-file", gpui_component::Size::Small)
                            .label("Choose .p12 / .pfx…")
                            .on_press_unless(busy, cx.listener(|this, _, _, cx| this.choose_certificate(cx))),
                    )
                    .child(gpui::text!(file))
                    .into_any_element(),
            ))
            .child(input("Passphrase", &panel.passphrase))
            .child(row("Or an identity", identities.into_any_element()))
            .child(input("Reason", &panel.reason))
            .child(input("Location", &panel.location))
            .child(input("Visible on page", &panel.page))
            .child(row("Position", corners.into_any_element()))
            .child(input("Timestamp authority", &panel.tsa))
            .child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(gpui::text!("Signing works offline. Entering a timestamp address sends a hash of the signature to that server.")),
            )
            .when_some(panel.error.clone(), |el, reason| {
                el.child(LiveRegion::new("pdf-sign-error", reason).assertive())
            })
            // Spec #779: the dialog action row — Cancel first, Sign a Copy
            // in the middle, Sign and Save last, right-aligned.
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        crate::ui::labeled_button("pdf-sign-cancel", gpui_component::Size::Small)
                            .label("Cancel")
                            .on_press_unless(busy, cx.listener(|this, _, w, cx| this.close_sign_panel(w, cx))),
                    )
                    .child(
                        crate::ui::labeled_button("pdf-sign-copy", gpui_component::Size::Small)
                            .label("Sign a Copy")
                            .on_press_unless(busy, cx.listener(|this, _, _, cx| this.sign_pdf(true, cx))),
                    )
                    .child(
                        crate::ui::labeled_button("pdf-sign-save", gpui_component::Size::Small)
                            .primary()
                            .label(if busy { "Signing…" } else { "Sign and Save" })
                            .on_press_unless(busy || panel.read_only, cx.listener(|this, _, _, cx| this.sign_pdf(false, cx))),
                    ),
            )
            .into_any_element()
    }
}

mod keychain;

#[cfg(test)]
#[path = "signing_tests.rs"]
mod tests;
