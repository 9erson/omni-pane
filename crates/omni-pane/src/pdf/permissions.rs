//! One-shot permission writes. The worker owns the only copy of the plan
//! outside the masked fields and never stores credentials in document state.
use super::*;
use crate::surface_a11y::OnTick as _;
use gpui_component::{checkbox::Checkbox, input::Escape};

pub(super) struct SavePermissions {
    pub path: PathBuf,
    pub expected: Stamp,
    pub copy: bool,
    pub current_owner: String,
    pub plan: PermissionPlan,
}

const MAX_PERMISSIONS_BYTES: u64 = 128 * 1024 * 1024;

fn is_read_only_path(path: &Path) -> bool {
    super::read_only_source(path) || fs::metadata(path).is_ok_and(|m| m.permissions().readonly())
}

impl SavePermissions {
    /// The file written, and its stamp.
    pub(super) fn run(
        self,
        pdfium: &Pdfium,
        doc: &PdfDocument<'_>,
    ) -> Result<(PathBuf, Stamp), SaveFailure> {
        let check = || crate::file_watch::check_save_conflict(&self.path, Some(self.expected));
        check().map_err(SaveFailure::Conflict)?;
        let output = self.output(pdfium, doc).map_err(SaveFailure::Refused)?;
        if !self.copy {
            let stamp = crate::save_flow::publish(&self.path, &output, Some(self.expected), None)?;
            return Ok((self.path, stamp));
        }
        let stem = self
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| SaveFailure::failed("Missing file name"))?;
        let copy = publish_copy(
            &self.path.with_file_name(format!("{stem}-copy.pdf")),
            |file| {
                io::Write::write_all(file, &output).map_err(|e| e.to_string())?;
                check()
            },
        )
        .map_err(SaveFailure::Failed)?;
        let stamp = Stamp::read(&copy);
        Ok((copy, stamp))
    }

    /// The bytes to write, checked in the actual viewer. Nothing is written
    /// when this refuses.
    fn output(&self, pdfium: &Pdfium, doc: &PdfDocument<'_>) -> Result<Vec<u8>, String> {
        if !self.copy {
            if super::read_only_source(&self.path) {
                return Err(
                    "Illustrator files and localized bundles are read only · export a PDF copy instead"
                        .into(),
                );
            }
            let source = fs::metadata(&self.path).map_err(|e| e.to_string())?;
            if source.permissions().readonly() {
                return Err("Read-only PDF · export a copy instead".into());
            }
        }
        if self.expected.len > MAX_PERMISSIONS_BYTES {
            return Err("PDF exceeds the 128 MiB permissions limit".into());
        }
        let protected = !export::unprotected(doc);
        // PDFium's save API cannot preserve security. Authenticate against
        // the original encrypted bytes, never against a decrypted snapshot.
        let bytes = if protected {
            fs::read(&self.path).map_err(|e| e.to_string())?
        } else {
            let bytes = doc
                .save_to_bytes()
                .map_err(|_| "Cannot serialize PDF edits")?;
            if bytes.len() as u64 > MAX_PERMISSIONS_BYTES {
                return Err("PDF exceeds the 128 MiB permissions limit".into());
            }
            bytes
        };
        let output = self
            .plan
            .apply(&bytes, protected.then_some(self.current_owner.as_str()))?;
        // Verify with the actual viewer before either publication path.
        let reopened = pdfium
            .load_pdf_from_byte_slice(&output, self.plan.open_password())
            .map_err(|_| "Cannot reopen the updated PDF")?;
        if reopened.pages().len() != doc.pages().len() {
            return Err("PDF page count changed while writing permissions".into());
        }
        drop(reopened);
        Ok(output)
    }
}

/// Which verb opened the dialog (#590).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SecurityVerb {
    Edit,
    Protect,
    Unlock,
}

pub(super) struct PermissionDialog {
    pub(super) verb: SecurityVerb,
    pub(super) current: Option<Entity<InputState>>,
    pub(super) open: Entity<InputState>,
    pub(super) owner: Entity<InputState>,
    allowed: [bool; 5],
    pub(super) read_only: bool,
    pub(super) error: Option<String>,
}

impl PdfView {
    fn permissions_edit_blocker(&self) -> Option<&'static str> {
        if self.form_busy() || self.form_draft || self.shape_text_draft {
            return Some("Finish or save pending form or text edits before changing permissions");
        }
        if self.keywords_dirty() {
            return Some("Save or revert keyword edits before changing permissions");
        }
        None
    }

    pub(super) fn edit_permissions(
        &mut self,
        verb: SecurityVerb,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.permission_dialog.is_some() || self.is_saving() || self.exporting.is_some() {
            return;
        }
        if let Some(reason) = self
            .redaction_export_blocker()
            .or_else(|| self.permissions_edit_blocker())
        {
            self.export_message = Some(reason.into());
            cx.notify();
            return;
        }
        if self.doc.is_none() || self.page_mutation {
            self.export_message =
                Some("Wait for an unlocked PDF to finish loading or editing".into());
            cx.notify();
            return;
        }
        if verb == SecurityVerb::Unlock && !self.info.protected {
            self.export_message = Some("This PDF has no password protection".into());
            cx.notify();
            return;
        }
        self.close_search(w, cx);
        self.export_format = None;
        self.export_message = None;
        self.next_batch = None;
        self.ocr.review = None;
        let mut field = || cx.new(|cx| InputState::new(w, cx).masked(true));
        let current = self.info.protected.then(&mut field);
        let open = field();
        let owner = field();
        if let Some(input) = &current {
            cx.subscribe(input, |_, _, _: &InputEvent, cx| cx.notify())
                .detach();
        }
        current
            .as_ref()
            .filter(|_| verb != SecurityVerb::Protect)
            .unwrap_or(&open)
            .update(cx, |input, cx| input.focus(w, cx));
        let read_only = is_read_only_path(&self.path);
        self.permission_dialog = Some(PermissionDialog {
            verb,
            current,
            open,
            owner,
            allowed: [true; 5],
            read_only,
            error: None,
        });
        cx.notify();
    }

    pub(super) fn close_permissions(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.is_saving() {
            return;
        }
        self.permission_dialog = None;
        self.rejoin_disk(w, cx);
        w.focus(&self.shell.focus, cx);
        cx.notify();
    }

    /// The watcher records a change while a dialog is open or a file is
    /// being written, but defers reloading. Once that ends, rejoin the disk
    /// revision if no edits remain.
    pub(super) fn rejoin_disk(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.is_dirty()
            && self
                .shell
                .watch
                .observed()
                .is_some_and(|s| s.changed_from(&self.info.stamp))
        {
            let message = self.export_message.clone();
            self.reload(w, cx);
            self.export_message = message;
        }
    }

    pub(super) fn write_permissions(&mut self, copy: bool, cx: &mut Context<Self>) {
        if self.is_saving() || self.page_mutation || self.doc.is_none() {
            return;
        }
        if !copy {
            if let Some(reason) = self
                .redaction_export_blocker()
                .or_else(|| self.permissions_edit_blocker())
            {
                if let Some(dialog) = &mut self.permission_dialog {
                    dialog.error = Some(reason.into());
                    cx.notify();
                }
                return;
            }
            if is_read_only_path(&self.path) {
                if let Some(dialog) = &mut self.permission_dialog {
                    dialog.error = Some("Read-only PDF · export a copy instead".into());
                    cx.notify();
                }
                return;
            }
        }
        let (Some(dialog), Some(doc)) = (&mut self.permission_dialog, &self.doc) else {
            return;
        };
        let value = |field: &Entity<InputState>| field.read(cx).value().to_string();
        let current_owner = dialog.current.as_ref().map(value).unwrap_or_default();
        if self.info.protected && current_owner.is_empty() {
            dialog.error = Some("Enter the current owner password to change permissions".into());
            cx.notify();
            return;
        }
        let plan = if dialog.verb == SecurityVerb::Unlock {
            Ok(PermissionPlan::unlock())
        } else {
            PermissionPlan::new(value(&dialog.open), value(&dialog.owner), dialog.allowed).and_then(
                |plan| match dialog.verb {
                    SecurityVerb::Protect if !plan.protects() => {
                        Err("Set an open or owner password to protect this PDF")
                    }
                    _ => Ok(plan),
                },
            )
        };
        let plan = match plan {
            Ok(plan) => plan,
            Err(reason) => {
                dialog.error = Some(reason.into());
                cx.notify();
                return;
            }
        };
        let request = SavePermissions {
            path: self.path.clone(),
            expected: self.info.stamp,
            copy,
            current_owner,
            plan,
        };
        dialog.error = None;
        let (reply, rx) = oneshot::channel();
        let worker = doc.worker.tx.clone();
        let request = WorkerReq::SetPermissions {
            doc_id: doc.id,
            request,
            reply,
        };
        // Sent at once, so a refresh cannot close the document first. A
        // request nobody takes drops its reply channel.
        let write = move || {
            let _ = worker.send(request);
            crate::save_flow::worker_reply(rx, "PDF worker unavailable")
        };
        let task = if copy {
            self.shell.run_copy(
                cx,
                |this| &mut this.shell,
                Self::copy_plan(),
                |cx| Self::place_written(write(), cx),
                |this, cx, result| {
                    let path = this.permissions_result(result, cx)?;
                    this.in_window(cx, move |this, w, cx| {
                        this.close_permissions(w, cx);
                        this.export_message = Some(format!("Saved copy · {}", name(&path)));
                    });
                    Ok(())
                },
            )
        } else {
            self.shell.run_save_reply(
                cx,
                |this| &mut this.shell,
                Self::save_plan(),
                |_| write(),
                |this, cx, result| {
                    let (_, stamp) = this.permissions_result(result, cx)?;
                    this.info.stamp = stamp;
                    this.session.commit_saved();
                    this.permission_dialog = None;
                    this.in_window(cx, |this, w, cx| {
                        w.focus(&this.shell.focus, cx);
                        this.reload(w, cx);
                    });
                    Ok(())
                },
            )
        };
        task.detach();
    }

    /// A failure keeps the dialog open with its reason.
    fn permissions_result<T>(
        &mut self,
        result: Result<T, SaveFailure>,
        cx: &mut Context<Self>,
    ) -> Result<T, String> {
        result.map_err(|failure| {
            let reason = failure.reason();
            match &mut self.permission_dialog {
                Some(dialog) => dialog.error = Some(reason.clone()),
                // The tab moved to another file, which closed the dialog.
                None => self.edit_status = Some(reason.clone()),
            }
            cx.notify();
            reason
        })
    }

    pub(super) fn permissions_panel(
        &self,
        dialog: &PermissionDialog,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row = |label: &'static str, field: &Entity<InputState>| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .w(px(155.))
                        .child(gpui::Text::new(label.into(), label.into())),
                )
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(field)
                            .aria_label(label)
                            .small()
                            .disabled(self.is_saving()),
                    ),
                )
        };
        let unlock = dialog.verb == SecurityVerb::Unlock;
        let (title, explanation) = match dialog.verb {
            SecurityVerb::Edit => (
                "Edit Permissions",
                "New settings replace existing protection. To remove protection, leave both new passwords blank and allow everything.",
            ),
            SecurityVerb::Protect => (
                "Protect PDF",
                "Set a password to open the file, an owner password to control what readers may do, or both.",
            ),
            SecurityVerb::Unlock => (
                "Unlock PDF",
                "Enter the owner password to remove all password protection.",
            ),
        };
        let panel = div()
            .id("pdf-permissions")
            .max_h(gpui::relative(0.8))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(cx.theme().popover)
            .text_size(px(13.))
            .on_action(cx.listener(|this, _: &Escape, w, cx| this.close_permissions(w, cx)))
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(gpui::text!(title)),
            )
            .child(gpui::text!(explanation))
            .when_some(dialog.current.as_ref(), |el, field| {
                el.child(row("Current owner password", field))
            })
            .when(!unlock, |el| {
                el.child(row("New open password", &dialog.open))
                    .child(row("New owner password", &dialog.owner))
                    .child(gpui::text!("Allow readers to"))
            });
        let mut switches = div().flex().flex_wrap().gap_2();
        for (i, label) in [
            "Print",
            "Copy text and graphics",
            "Add annotations",
            "Insert or delete pages",
            "Fill forms",
        ]
        .into_iter()
        .enumerate()
        {
            switches = switches.child(
                Checkbox::new(("pdf-allow", i))
                    .label(label)
                    .checked(dialog.allowed[i])
                    .when(self.is_saving(), |tick| tick.disabled(true))
                    .when(!self.is_saving(), |tick| {
                        tick.on_tick(cx.listener(move |this, checked: &bool, _, cx| {
                            if let Some(dialog) = &mut this.permission_dialog {
                                dialog.allowed[i] = *checked;
                                if i == 2 && *checked {
                                    dialog.allowed[4] = true;
                                }
                                if i == 4 && !*checked {
                                    dialog.allowed[2] = false;
                                }
                                dialog.error = None;
                                cx.notify();
                            }
                        }))
                    }),
            );
        }
        let busy = self.is_saving();
        let disabled = busy
            || dialog
                .current
                .as_ref()
                .is_some_and(|f| f.read(cx).value().is_empty());
        let hint = "Restrictions require an owner password and a compatible reader. Annotations include form filling.";
        panel
            .when(!unlock, |el| {
                el.child(switches).child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child(gpui::text!(hint)),
                )
            })
            .when_some(dialog.error.clone(), |el, reason| {
                el.child(LiveRegion::new("pdf-permissions-error", reason).assertive())
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        crate::ui::labeled_button(
                            "pdf-permissions-save",
                            gpui_component::Size::Small,
                        )
                        .primary()
                        .when(dialog.read_only, |b| {
                            b.tooltip("Read-only PDF · export a copy instead")
                        })
                        .label(if busy { "Saving…" } else { "Save PDF" })
                        .on_press_unless(
                            disabled || dialog.read_only,
                            cx.listener(|this, _, _, cx| this.write_permissions(false, cx)),
                        ),
                    )
                    .child(
                        crate::ui::labeled_button(
                            "pdf-permissions-copy",
                            gpui_component::Size::Small,
                        )
                        .label("Export Copy")
                        .on_press_unless(
                            disabled,
                            cx.listener(|this, _, _, cx| this.write_permissions(true, cx)),
                        ),
                    )
                    .child(
                        crate::ui::labeled_button(
                            "pdf-permissions-cancel",
                            gpui_component::Size::Small,
                        )
                        .label("Cancel")
                        .on_press_unless(
                            busy,
                            cx.listener(|this, _, w, cx| this.close_permissions(w, cx)),
                        ),
                    ),
            )
            .into_any_element()
    }
}
