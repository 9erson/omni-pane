use gpui::{App, Context, Entity, FocusHandle, Focusable, Render, Window, div, prelude::*};
use gpui_component::{
    Sizable,
    button::Button,
    input::{Input, InputState},
};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
};

const PAGE: u64 = 64 * 1024;

struct Page {
    text: String,
    start: u64,
    end: u64,
    size: u64,
}

fn read_page(path: &Path, requested: u64) -> Result<Page, String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let size = file.metadata().map_err(|e| e.to_string())?.len();
    let start = requested.min(size);
    // Read a few extra bytes on each side so a UTF-8 code point is never split.
    let base = start.saturating_sub(3);
    file.seek(SeekFrom::Start(base))
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(PAGE + 6)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let mut from = ((start - base) as usize).min(bytes.len());
    while from < bytes.len() && bytes[from] & 0xc0 == 0x80 {
        from += 1;
    }
    let mut to = ((start - base + PAGE) as usize).min(bytes.len());
    while to < bytes.len() && bytes[to] & 0xc0 == 0x80 {
        to += 1;
    }
    let data = &bytes[from..to.max(from)];
    if data.contains(&0) {
        return Err("Binary data (NUL byte detected)".into());
    }
    let text = std::str::from_utf8(data)
        .map_err(|_| "Binary or invalid UTF-8 data".to_string())?
        .to_owned();
    Ok(Page {
        text,
        start: base + from as u64,
        end: base + to as u64,
        size,
    })
}

pub struct LargeFile {
    path: PathBuf,
    input: Entity<InputState>,
    text: String,
    start: u64,
    end: u64,
    size: u64,
    longest: Option<usize>,
    error: Option<String>,
    generation: u64,
    offset: u64,
    /// The owning tab's dispatch path: activation-before-dispatch on this
    /// tab, so surface actions act on their own tab in background panes.
    pub(crate) workspace_run: Option<Arc<dyn Fn(crate::commands::Command, &mut Window, &mut App)>>,
}
impl LargeFile {
    pub fn new(
        path: PathBuf,
        on_command: Arc<dyn Fn(crate::commands::Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).multi_line(true));
        let mut result = Self {
            path,
            input,
            text: String::new(),
            start: 0,
            end: 0,
            size: 0,
            longest: None,
            error: None,
            generation: 0,
            offset: 0,
            workspace_run: Some(on_command),
        };
        result.load(0, window, cx);
        result
    }
    pub(super) fn footer_range(&self) -> String {
        omni_core::tab_footer::TabFooterInfo::byte_range(self.start, self.end, self.size)
    }

    pub(super) fn footer_error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn summary(&self) -> omni_core::tab_footer::TabSummary {
        omni_core::tab_footer::TabSummary::LargeFile {
            file_size: self.size,
            file_type: self.error.clone().unwrap_or_else(|| "UTF-8 text".into()),
        }
    }

    pub(super) fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.path = path;
        self.load(self.offset, window, cx);
    }

    pub fn metadata(&self) -> Vec<(String, String)> {
        if let Some(error) = &self.error {
            return vec![(
                "Read error".into(),
                format!("Byte {} · {error}", self.offset),
            )];
        }
        let Some(longest) = self.longest else {
            return vec![("Page".into(), "Loading".into())];
        };
        vec![
            (
                "Loaded bytes".into(),
                format!("{}..{} of {}", self.start, self.end, self.size),
            ),
            (
                "Encoding evidence".into(),
                "Valid UTF-8 in loaded page".into(),
            ),
            ("Longest page line".into(), format!("{longest} characters")),
        ]
    }
    fn load(&mut self, offset: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.offset = offset;
        self.generation += 1;
        let generation = self.generation;
        let path = self.path.clone();
        let work = cx.background_executor().spawn(async move {
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            (size, read_page(&path, offset))
        });
        cx.spawn_in(window, async move |weak, cx| {
            let (size, result) = work.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                this.size = size;
                match result {
                    Ok(page) => {
                        this.start = page.start;
                        this.end = page.end;
                        this.size = page.size;
                        this.longest = Some(
                            page.text
                                .lines()
                                .map(|line| line.chars().count())
                                .max()
                                .unwrap_or(0),
                        );
                        this.text = page.text;
                        this.error = None;
                        let text = this.text.clone();
                        this.input
                            .update(cx, |input, cx| input.set_value(text, window, cx));
                    }
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
impl Focusable for LargeFile {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}
impl Render for LargeFile {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new("start")
                            .small()
                            .label("Start")
                            .on_click(cx.listener(|this, _, w, cx| this.load(0, w, cx))),
                    )
                    .child(
                        Button::new("previous")
                            .small()
                            .label("Previous")
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.load(this.offset.saturating_sub(PAGE), w, cx)
                            })),
                    )
                    .child(
                        Button::new("next")
                            .small()
                            .label("Next")
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.load(
                                    this.offset
                                        .saturating_add(PAGE)
                                        .min(this.size.saturating_sub(1) / PAGE * PAGE),
                                    w,
                                    cx,
                                )
                            })),
                    )
                    .child(
                        Button::new("end")
                            .small()
                            .label("End")
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.load(this.size.saturating_sub(1) / PAGE * PAGE, w, cx)
                            })),
                    )
                    .child(format!("{}–{} / {} bytes", self.start, self.end, self.size)),
            )
            .when_some(self.error.clone(), |el, error| {
                el.child(div().child(error))
                    .child(div().child(self.path.display().to_string()))
                    .child(
                        Button::new("open-with")
                            .small()
                            .label("Open With…")
                            .on_click(cx.listener(|this, _, w, cx| {
                                if let Some(run) = &this.workspace_run {
                                    run(crate::commands::Command::OpenWith, w, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("reveal")
                            .small()
                            .label("Show in Finder")
                            .on_click(cx.listener(|this, _, w, cx| {
                                if let Some(run) = &this.workspace_run {
                                    run(crate::commands::Command::ShowInFinder, w, cx);
                                }
                            })),
                    )
            })
            .when(self.error.is_none(), |el| {
                el.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(Input::new(&self.input).disabled(true)),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn boundary_and_binary() {
        let path = std::env::temp_dir().join(format!("omni-large-file-{}", std::process::id()));
        let mut data = vec![b'a'; PAGE as usize - 1];
        data.extend_from_slice("€tail".as_bytes());
        std::fs::write(&path, &data).unwrap();
        let first = read_page(&path, 0).unwrap();
        let second = read_page(&path, PAGE).unwrap();
        assert_eq!(format!("{}{}", first.text, second.text).as_bytes(), data);
        assert_eq!(read_page(&path, 0).unwrap().text, first.text);
        std::fs::write(&path, [0x80, 0x80, 0xff]).unwrap();
        assert!(read_page(&path, 0).is_err());
        assert!(read_page(&path, PAGE).is_ok());
        std::fs::write(&path, b"hello\0world").unwrap();
        assert!(read_page(&path, 0).is_err());
        std::fs::remove_file(path).unwrap();
    }
}
