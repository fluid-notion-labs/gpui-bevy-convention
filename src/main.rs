//! A git history browser on an infinite canvas: commit list on the left,
//! and every file touched by the selected commit as its own panel on the
//! canvas.
//!
//! The successor of the old single-diff-pane layout (and of the bevy cube
//! card, which moved to the `gpui-bevy` crate's `transparent_cubes`
//! example): the commit's diff is split per file by the git model, and
//! the canvas lays the file panels out in a grid that pans (scroll over
//! empty space) and zooms (ctrl+scroll, around the cursor). Each panel
//! scrolls its own diff lines.

use std::sync::Arc;

use git::{CommitSummary, GitLog};
use gpui::{
    div, prelude::*, px, size, App, Application, Bounds, ClickEvent, Context, DispatchPhase,
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement,
    Pixels, Point, Render, ScrollWheelEvent, SharedString, Styled, Window, WindowBounds,
    WindowOptions, rgb, uniform_list,
};
use gpui_wgpu::{GpuContext, GpuContextConfig, wgpu};

mod git;

fn main() {
    let _ = env_logger::try_init();

    let config = GpuContextConfig::default().with_all_adapter_features(true);
    // r600 (pre-GCN AMD, GL-only): the shared device must hide the storage
    // buffers the driver reports for compute/fragment but cannot provide in
    // the vertex stage. Auto-detected; R600_COMPAT=1/0 overrides. On modern
    // hardware this is a no-op. gpui itself needs this on this machine, even
    // without a bevy card.
    let config = match gpui_bevy::r600_compat() {
        true => config.with_constrained_limits(wgpu::Limits {
            max_storage_buffers_per_shader_stage: 0,
            ..Default::default()
        }),
        false => config,
    };
    let gpu_context = GpuContext::new(config);
    let platform = gpui_linux::current_platform_with_gpu(gpu_context);

    Application::with_platform(platform).run(|cx: &mut App| {
        let bounds = Bounds {
            origin: Default::default(),
            size: size(px(1100.0), px(750.0)),
        };
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| {
                let repo_path = std::env::var("REPO_PATH")
                    .unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_string());
                let git = match GitLog::open(std::path::Path::new(&repo_path)) {
                    Ok(log) => Some(log),
                    Err(error) => {
                        eprintln!("git: {error}");
                        None
                    }
                };
                let selected =
                    git.as_ref().and_then(|log| log.commits.first().map(|c| c.id.clone()));
                let commits = git.as_ref().map_or_else(Vec::new, |log| log.commits.clone());
                cx.new(|_| CanvasWindow {
                    git,
                    commits: Arc::new(commits),
                    selected,
                    panels: None,
                    pan: Point::new(px(0.0), px(0.0)),
                    zoom: 1.0,
                    pan_drag: None,
                })
            },
        )
        .expect("failed to open window");

        cx.activate(true);
    });
}

// ---------------------------------------------------------------------------
// canvas layout
// ---------------------------------------------------------------------------

/// Sidebar width for the commit list.
const SIDEBAR_WIDTH: f32 = 280.0;
const COMMIT_ROW_HEIGHT: f32 = 34.0;

/// One visual row of diff lines in a file panel.
const ROW_HEIGHT: f32 = 18.0;

/// Canvas layout: a summary card, then a grid of file panels.
const SUMMARY_POS: (f32, f32) = (40.0, 40.0);
const SUMMARY_SIZE: (f32, f32) = (440.0, 84.0);
const PANEL_SIZE: (f32, f32) = (440.0, 560.0);
const GRID_COLS: usize = 3;
const GAP: f32 = 24.0;
const GRID_ORIGIN: (f32, f32) = (40.0, 148.0);

/// Canvas-space position of file panel `index` in the grid.
fn panel_pos(index: usize) -> (f32, f32) {
    let col = index % GRID_COLS;
    let row = index / GRID_COLS;
    (
        GRID_ORIGIN.0 + (PANEL_SIZE.0 + GAP) * col as f32,
        GRID_ORIGIN.1 + (PANEL_SIZE.1 + GAP) * row as f32,
    )
}

// ---------------------------------------------------------------------------
// the app state
// ---------------------------------------------------------------------------

/// One file's diff, as a canvas panel.
#[derive(Clone)]
struct FilePanel {
    path: String,
    added: usize,
    removed: usize,
    truncated: bool,
    /// (added, text) — context lines are skipped by the git model.
    lines: Arc<Vec<(bool, String)>>,
}

/// Everything the canvas shows for the selected commit.
struct Panels {
    subject: String,
    author: String,
    files: Vec<FilePanel>,
    total_files: usize,
}

struct CanvasWindow {
    git: Option<GitLog>,
    /// Shared snapshot for the sidebar's uniform_list closure.
    commits: Arc<Vec<CommitSummary>>,
    selected: Option<String>,
    /// Built file panels, cached per selected commit.
    panels: Option<(String, Arc<Panels>)>,
    pan: Point<Pixels>,
    zoom: f32,
    /// Active middle-button drag: pointer position and pan at drag start.
    pan_drag: Option<(Point<Pixels>, Point<Pixels>)>,
}

impl CanvasWindow {
    fn card_bounds(&self, (x, y, w, h): (f32, f32, f32, f32)) -> Bounds<Pixels> {
        Bounds {
            origin: Point::new(px(x * self.zoom) + self.pan.x, px(y * self.zoom) + self.pan.y),
            size: size(px(w * self.zoom), px(h * self.zoom)),
        }
    }

    /// (Re)builds the file panels when the selection changed.
    fn panels(&mut self) -> Option<Arc<Panels>> {
        if let Some(selected) = self.selected.clone() {
            let needs_rebuild = self.panels.as_ref().map_or(true, |(id, _)| *id != selected);
            if needs_rebuild {
                let built = self.git.as_mut().and_then(|log| log.diff(&selected).cloned());
                let panels = built.map(|diff| Panels {
                    subject: diff.subject,
                    author: diff.author,
                    files: diff
                        .files
                        .iter()
                        .map(|file| FilePanel {
                            path: file.path.clone(),
                            added: file.added,
                            removed: file.removed,
                            truncated: file.truncated,
                            lines: Arc::new(
                                file.lines
                                    .iter()
                                    .map(|(added, text)| {
                                        (*added, text.chars().take(120).collect())
                                    })
                                    .collect(),
                            ),
                        })
                        .collect(),
                    total_files: diff.total_files,
                });
                self.panels = panels.map(|p| (selected.clone(), Arc::new(p)));
            }
        }
        self.panels.as_ref().map(|(_, panels)| panels.clone())
    }
}

// ---------------------------------------------------------------------------
// the view: commit sidebar | infinite canvas of file panels
// ---------------------------------------------------------------------------

impl Render for CanvasWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Middle-button drag pans the canvas from anywhere — over panels
        // and empty space alike. Move is a global listener; down/up are
        // bound on the canvas div below.
        window.on_mouse_event({
            let view = cx.entity();
            move |event: &MouseMoveEvent, phase: DispatchPhase, _: &mut Window, cx: &mut App| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                view.update(cx, |this, cx| {
                    if let Some((start, pan)) = this.pan_drag {
                        this.pan = pan + (event.position - start);
                        cx.notify();
                    }
                });
            }
        });

        let panels = self.panels();
        let commits = self.commits.clone();
        let selected = self.selected.clone();
        let view = cx.entity();

        // Screen-space bounds of every canvas card, for scroll routing:
        // over a card the wheel scrolls the card's own list; over empty
        // canvas it pans.
        let mut card_bounds = Vec::new();
        card_bounds.push(self.card_bounds((SUMMARY_POS.0, SUMMARY_POS.1, SUMMARY_SIZE.0, SUMMARY_SIZE.1)));
        for index in 0..panels.as_ref().map_or(0, |p| p.files.len()) {
            let (x, y) = panel_pos(index);
            card_bounds.push(self.card_bounds((x, y, PANEL_SIZE.0, PANEL_SIZE.1)));
        }
        let card_bounds = Arc::new(card_bounds);

        // --- left: commit sidebar (virtualized) ---
        let sidebar = div()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(0x181825))
            .border_r_1()
            .border_color(rgb(0x313244))
            .child(
                div()
                    .p_2()
                    .text_xs()
                    .text_color(rgb(0xa6adc8))
                    .child(format!("commits ({})", commits.len())),
            )
            .child(
                div().pt_1().px_1().flex_1().flex().flex_col().child(
                uniform_list("commit-list", commits.len(), {
                    let commits = commits.clone();
                    let selected = selected.clone();
                    let view = view.clone();
                    move |range, _, _| {
                        range
                            .map(|i| {
                                let commit = &commits[i];
                                let is_selected =
                                    selected.as_deref() == Some(commit.id.as_str());
                                div()
                                    .id(SharedString::from(format!("commit-{}", commit.id)))
                                    .h(px(COMMIT_ROW_HEIGHT))
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .justify_center()
                                    .px_3()
                                    .cursor_pointer()
                                    .bg(if is_selected {
                                        rgb(0x45475a)
                                    } else {
                                        rgb(0x181825)
                                    })
                                    .hover(move |style| {
                                        if is_selected {
                                            style
                                        } else {
                                            style.bg(rgb(0x313244))
                                        }
                                    })
                                    .on_click({
                                        let id = commit.id.clone();
                                        let view = view.clone();
                                        move |_: &ClickEvent, _, cx: &mut gpui::App| {
                                            view.update(cx, |this, cx| {
                                                this.selected = Some(id.clone());
                                                cx.notify();
                                            });
                                        }
                                    })
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(0x89b4fa))
                                            .child(commit.short.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(0xcdd6f4))
                                            .child(commit.subject.clone()),
                                    )
                            })
                            .collect()
                    }
                })
                .flex_1()),
            );

        // --- the infinite canvas ---
        let mut canvas = div()
            .id("canvas")
            .flex_1()
            .h_full()
            .overflow_hidden()
            .bg(rgb(0x11111b))
            .on_mouse_down(MouseButton::Middle, {
                let view = view.clone();
                move |event: &MouseDownEvent, _: &mut Window, cx: &mut App| {
                    view.update(cx, |this, cx| {
                        this.pan_drag = Some((event.position, this.pan));
                        cx.notify();
                    });
                }
            })
            .on_mouse_up(MouseButton::Middle, {
                let view = view.clone();
                move |_: &MouseUpEvent, _: &mut Window, cx: &mut App| {
                    view.update(cx, |this, cx| {
                        this.pan_drag = None;
                        cx.notify();
                    });
                }
            })
            .on_scroll_wheel({
                let card_bounds = card_bounds.clone();
                cx.listener(move |this: &mut Self, event: &ScrollWheelEvent, _, cx| {
                    let delta = event.delta.pixel_delta(px(20.0));
                    if event.modifiers.control {
                        let old_zoom = this.zoom;
                        this.zoom =
                            (old_zoom * 1.1f32.powf(delta.y.as_f32() / 20.0)).clamp(0.2, 4.0);
                        let cursor = event.position;
                        let canvas_point = (cursor - this.pan) / old_zoom;
                        this.pan = cursor - canvas_point * this.zoom;
                    } else if card_bounds.iter().any(|b| b.contains(&event.position)) {
                        return; // a card's list scrolls itself
                    } else {
                        this.pan = this.pan + delta;
                    }
                    cx.notify();
                })
            });

        // --- summary card ---
        let summary_bounds = self.card_bounds((SUMMARY_POS.0, SUMMARY_POS.1, SUMMARY_SIZE.0, SUMMARY_SIZE.1));
        canvas = canvas.child(
            div()
                .absolute()
                .left(summary_bounds.origin.x)
                .top(summary_bounds.origin.y)
                .w(summary_bounds.size.width)
                .h(summary_bounds.size.height)
                .flex()
                .flex_col()
                .justify_center()
                .px_3()
                .rounded_md()
                .border_1()
                .border_color(rgb(0x45475a))
                .bg(rgb(0x1e1e2e))
                .overflow_hidden()
                .child(match panels.as_ref() {
                    Some(panels) => {
                        let files_label = if panels.files.len() == panels.total_files {
                            format!("{} files", panels.total_files)
                        } else {
                            format!("{} of {} files", panels.files.len(), panels.total_files)
                        };
                        div().flex().flex_col().gap_1()
                            .child(div().text_sm().text_color(rgb(0xcdd6f4)).truncate().child(panels.subject.clone()))
                            .child(
                                div().flex().gap_3().text_xs().text_color(rgb(0xa6adc8))
                                    .child(panels.author.clone())
                                    .child(files_label),
                            )
                    }
                    None => div()
                        .text_sm()
                        .text_color(rgb(0x6c7086))
                        .child("select a commit"),
                }),
        );

        // --- file panels ---
        if let Some(panels) = panels.as_ref() {
            for (index, file) in panels.files.iter().enumerate() {
                let (x, y) = panel_pos(index);
                let bounds = self.card_bounds((x, y, PANEL_SIZE.0, PANEL_SIZE.1));
                let lines = file.lines.clone();
                let line_count = lines.len();
                let list_id = SharedString::from(format!("file-{index}"));

                canvas = canvas.child(
                    div()
                        .absolute()
                        .left(bounds.origin.x)
                        .top(bounds.origin.y)
                        .w(bounds.size.width)
                        .h(bounds.size.height)
                        .flex()
                        .flex_col()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(0x313244))
                        .bg(rgb(0x181825))
                        .overflow_hidden()
                        // header: path + stats
                        .child(
                            div()
                                .px_2()
                                .py_1()
                                .flex()
                                .items_center()
                                .justify_between()
                                .bg(rgb(0x1e1e2e))
                                .border_b_1()
                                .border_color(rgb(0x313244))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(0xf9e2af))
                                        .truncate()
                                        .child(file.path.clone()),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .text_xs()
                                        .child(
                                            div().text_color(rgb(0xa6e3a1)).child(format!("+{}", file.added)),
                                        )
                                        .child(
                                            div().text_color(rgb(0xf38ba8)).child(format!("-{}", file.removed)),
                                        ),
                                ),
                        )
                        // diff lines (virtualized)
                        .child(
                            uniform_list(list_id, line_count, move |range, _, _| {
                                range
                                    .map(|i| {
                                        let (added, text) = &lines[i];
                                        div()
                                            .h(px(ROW_HEIGHT))
                                            .w_full()
                                            .px_2()
                                            .flex()
                                            .items_center()
                                            .text_xs()
                                            .line_height(px(ROW_HEIGHT))
                                            .text_color(if *added {
                                                rgb(0xa6e3a1)
                                            } else {
                                                rgb(0xf38ba8)
                                            })
                                            .truncate()
                                            .child(format!(
                                                "{} {text}",
                                                if *added { "+" } else { "-" }
                                            ))
                                    })
                                    .collect()
                            })
                            .flex_1(),
                        )
                        // truncation notice
                        .when(file.truncated, |panel| {
                            panel.child(
                                div()
                                    .px_2()
                                    .py_1()
                                    .text_xs()
                                    .text_color(rgb(0x6c7086))
                                    .border_t_1()
                                    .border_color(rgb(0x313244))
                                    .child("… truncated"),
                            )
                        }),
                );
            }
        }

        // HUD.
        let files_label = panels
            .as_ref()
            .map_or_else(|| "no commit".to_string(), |p| format!("{} files", p.files.len()));
        canvas = canvas.child(
            div()
                .absolute()
                .top_2()
                .left_2()
                .px_2()
                .py_1()
                .rounded_sm()
                .bg(rgb(0x313244))
                .text_xs()
                .text_color(rgb(0xcdd6f4))
                .child(format!(
                    "{files_label} · zoom {:.2} · scroll empty canvas: pan · middle-drag: pan · ctrl+scroll: zoom",
                    self.zoom,
                )),
        );

        div()
            .id("root")
            .flex()
            .w_full()
            .h_full()
            .bg(rgb(0x11111b))
            .child(sidebar)
            .child(canvas)
    }
}
