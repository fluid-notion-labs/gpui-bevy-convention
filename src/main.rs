//! A git history browser on an infinite canvas of texture windows.
//!
//! The commit list lives in the host window's sidebar. Every file touched
//! by the selected commit becomes its own GPUI texture window: rendered
//! through the normal pipeline into an offscreen texture, composited onto
//! the canvas by the host (`Window::paint_texture_window`), sized to its
//! content (`Window::measure_root` + `resize`), and culled when it scrolls
//! far out of view. Zooming re-samples the textures on the GPU — text is
//! never re-rasterized at the zoomed size, so zoomed-out panels stay
//! readable thumbnails instead of mush.
//!
//! Controls: scroll zooms (around the cursor), middle-drag pans, clicking
//! a commit rebuilds the panel grid. Based on the repackage's
//! `infinite_canvas` example.

use std::sync::Arc;

use git::{CommitSummary, GitLog};
use gpui::{
    prelude::*, px, rgb, size, point, canvas, div, uniform_list, AnyWindowHandle, App,
    Application, AvailableSpace, Bounds, ClickEvent, Context, DispatchEventResult,
    DispatchPhase, IntoElement,
    MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent, ParentElement,
    Pixels, PlatformInput, Point, Render, ScrollWheelEvent, SharedString, Size, Styled,
    TextureWindowOptions, Window, WindowBounds, WindowDecorations,
    WindowHandle, WindowOptions,
};
use gpui_component::{Icon, IconName, TitleBar, theme};
use gpui_wgpu::{GpuContext, GpuContextConfig, wgpu};

mod git;

fn main() {
    let _ = env_logger::try_init();

    let config = GpuContextConfig::default().with_all_adapter_features(true);
    // r600 (pre-GCN AMD, GL-only): the shared device must hide the storage
    // buffers the driver reports for compute/fragment but cannot provide in
    // the vertex stage. Auto-detected; R600_COMPAT=1/0 overrides.
    let config = match gpui_bevy::r600_compat() {
        true => config.with_constrained_limits(wgpu::Limits {
            max_storage_buffers_per_shader_stage: 0,
            ..Default::default()
        }),
        false => config,
    };
    let gpu_context = GpuContext::new(config);
    let platform = gpui_linux::current_platform_with_gpu(gpu_context);

    Application::with_platform(platform)
        .with_assets(gpui_kit_assets::AllAssets)
        .run(|cx: &mut App| {
        // Window dressing: initialise the kit's theme (dark, matching the
        // app palette) so the client-side TitleBar renders right.
        theme::init(cx);
        theme::Theme::change(theme::ThemeMode::Dark, None, cx);
        let bounds = Bounds {
            origin: Default::default(),
            size: size(px(1100.0), px(750.0)),
        };
        // Repo comes from the first CLI arg, then REPO_PATH, then this repo.
        let repo_path = std::env::args().nth(1)
            .or_else(|| std::env::var("REPO_PATH").ok())
            .unwrap_or_else(|| env!("CARGO_MANIFEST_DIR").to_string());
        let repo_name = repo_path
            .rsplit('/')
            .find(|part| !part.is_empty())
            .unwrap_or("repo");
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                // The TitleBar element draws itself and moves the window via
                // start_window_move, so the compositor must not add its own.
                window_decorations: Some(WindowDecorations::Client),
                ..TitleBar::window_options()
            },
            |_, cx| {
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
                cx.new(|cx| {
                    let mut this = CanvasWindow {
                        title: format!("git canvas — {repo_name}"),
                        git,
                        commits: Arc::new(commits),
                        selected,
                        panels: Vec::new(),
                        // Start panels to the right of the floating sidebar.
                        pan: point(px(SIDEBAR_WIDTH + GAP), px(20.0)),
                        zoom: 1.0,
                        hover: None,
                        focused: None,
                        dragging: None,
                        maximized: None,
                        overlay_rects: Vec::new(),
                    };
                    if let Some(id) = this.selected.clone() {
                        this.load_commit(&id, cx);
                    }
                    this
                })
            },
        )
        .expect("failed to open window");

        cx.activate(true);
    });
}

// ---------------------------------------------------------------------------
// layout
// ---------------------------------------------------------------------------

/// Sidebar width for the commit list.
const SIDEBAR_WIDTH: f32 = 280.0;
const COMMIT_ROW_HEIGHT: f32 = 46.0;
const COMMIT_LINE_HEIGHT: f32 = 20.0;

/// Canvas layout: file panels in a grid of fixed-width columns; panel
/// heights come from `measure_root` (guessed from line counts until the
/// panel is first opened), rows advance by the tallest panel.
const COLUMNS: usize = 3;
const PANEL_W: f32 = 440.0;
const GAP: f32 = 24.0;
/// Panels this far outside the viewport (canvas space) are closed.
const CULL_MARGIN: f32 = 200.0;

/// Rough height of a card before its texture window has been measured.
const HEADER_H: f32 = 40.0;
const LINE_H: f32 = 18.0;

/// Max diff lines per panel. A panel's texture must stay within the
/// GPU's max texture size (8192 on this HD 5770): at 18px per line plus
/// header, 380 lines is the safe ceiling. Larger diffs are split across
/// "path (part n/m)" panels — nothing is truncated.
const MAX_PANEL_LINES: usize = 380;

fn guess_height(lines: usize) -> f32 {
    HEADER_H + lines as f32 * LINE_H + 8.0
}

// ---------------------------------------------------------------------------
// the card: an ordinary view that doesn't know it lives in a texture window
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct FileCard {
    path: String,
    added: usize,
    removed: usize,
    /// (added, text) — context lines are skipped by the git model.
    lines: Vec<(bool, String)>,
}

impl Render for FileCard {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // Active tint: the host calls set_texture_active on click, so the
        // focused panel's border lights up.
        let active = window.is_window_active();
        div()
            .id("card")
            .w_full()
            .p_3()
            .flex()
            .flex_col()
            .rounded_md()
            .border_1()
            .border_color(rgb(if active { 0x89b4fa } else { 0x313244 }))
            .bg(rgb(0x181825))
            .hover(|style| style.bg(rgb(0x1e1e2e)))
            .overflow_hidden()
            // header: path + stats, separated by a hairline
            .child(
                div()
                    .pb_2()
                    .mb_2()
                    .border_b_1()
                    .border_color(rgb(0x313244))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0xf9e2af))
                            .truncate()
                            .child(self.path.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .text_xs()
                            .child(
                                div()
                                    .text_color(rgb(0xa6e3a1))
                                    .child(format!("+{}", self.added)),
                            )
                            .child(
                                div()
                                    .text_color(rgb(0xf38ba8))
                                    .child(format!("-{}", self.removed)),
                            ),
                    ),
            )
            // diff lines: the whole file, no truncation
            .children(self.lines.iter().map(|(added, text)| {
                div()
                    .h(px(LINE_H))
                    .w_full()
                    .flex()
                    .items_center()
                    .text_xs()
                    .line_height(px(LINE_H))
                    .text_color(if *added {
                        rgb(0xa6e3a1)
                    } else {
                        rgb(0xf38ba8)
                    })
                    .truncate()
                    .child(format!("{} {text}", if *added { "+" } else { "-" }))
            }))
    }
}

// ---------------------------------------------------------------------------
// the host: commit sidebar | infinite canvas of texture-window panels
// ---------------------------------------------------------------------------

/// One file panel's slot on the canvas.
struct PanelSlot {
    card: FileCard,
    /// Canvas-space origin; laid out from measured sizes.
    origin: Point<Pixels>,
    /// Measured size, or the guess until the panel has been opened.
    size: Size<Pixels>,
    /// Open while the panel is near the viewport.
    window: Option<WindowHandle<FileCard>>,
}

struct CanvasWindow {
    /// Shown in the client-side title bar.
    title: String,
    git: Option<GitLog>,
    /// Shared snapshot for the sidebar's uniform_list closure.
    commits: Arc<Vec<CommitSummary>>,
    selected: Option<String>,
    panels: Vec<PanelSlot>,
    pan: Point<Pixels>,
    zoom: f32,
    hover: Option<usize>,
    /// Panel that received the last MouseDown (gets the MouseUp even if
    /// the cursor moved away).
    focused: Option<usize>,
    /// Active middle-button drag: pointer position and pan at drag start.
    dragging: Option<(Point<Pixels>, Point<Pixels>)>,
    /// Maximised pane: index plus the pan/zoom to restore to when toggled
    /// off. Cleared when the pane is closed or the commit changes.
    maximized: Option<(usize, Point<Pixels>, f32)>,
    /// Screen-space rects of the per-pane overlay buttons, rebuilt each
    /// render; mouse events inside them are not forwarded to the panes.
    overlay_rects: Vec<Bounds<Pixels>>,
}

impl CanvasWindow {
    /// Rebuilds the panel slots for a commit, splitting large diffs into
    /// chunks that stay within the GPU's max texture size. Windows are
    /// opened lazily by `sync_visibility` as the panels scroll into view.
    fn load_commit(&mut self, id: &str, cx: &mut Context<Self>) {
        for index in 0..self.panels.len() {
            self.close_panel(index, cx);
        }
        self.panels.clear();
        self.hover = None;
        self.focused = None;
        self.maximized = None;
        let diff = self.git.as_mut().and_then(|log| log.diff(id).cloned());
        self.panels = diff.map_or_else(Vec::new, |diff| {
            let mut panels = Vec::new();
            for file in diff.files {
                let parts = file.lines.len().div_ceil(MAX_PANEL_LINES);
                for (part, chunk) in file.lines.chunks(MAX_PANEL_LINES).enumerate() {
                    let path = if parts > 1 {
                        format!("{} (part {}/{})", file.path, part + 1, parts)
                    } else {
                        file.path.clone()
                    };
                    panels.push(PanelSlot {
                        card: FileCard {
                            path,
                            added: file.added,
                            removed: file.removed,
                            lines: chunk.to_vec(),
                        },
                        origin: point(px(0.0), px(0.0)),
                        size: size(px(PANEL_W), px(guess_height(chunk.len()))),
                        window: None,
                    });
                }
            }
            panels
        });
        self.layout();
    }

    /// Union of all panel rects, in canvas space.
    fn content_bounds(&self) -> Option<Bounds<Pixels>> {
        self.panels.iter().fold(None, |acc, panel| {
            let bounds = Bounds {
                origin: panel.origin,
                size: panel.size,
            };
            Some(match acc {
                None => bounds,
                Some(acc) => acc.union(&bounds),
            })
        })
    }

    /// Keeps at least a strip of the panel grid inside the viewport, so
    /// panning and zooming can never lose the content entirely.
    fn clamp_pan(&mut self, viewport: Size<Pixels>) {
        let Some(content) = self.content_bounds() else {
            return;
        };
        let strip = px(80.0);
        let vis_left = px(SIDEBAR_WIDTH) + strip;
        let vis_right = viewport.width - strip;
        let vis_top = strip;
        let vis_bottom = viewport.height - strip;
        let left = self.pan.x + content.left() * self.zoom;
        let right = self.pan.x + content.right() * self.zoom;
        let top = self.pan.y + content.top() * self.zoom;
        let bottom = self.pan.y + content.bottom() * self.zoom;
        if right < vis_left {
            self.pan.x += vis_left - right;
        }
        if left > vis_right {
            self.pan.x -= left - vis_right;
        }
        if bottom < vis_top {
            self.pan.y += vis_top - bottom;
        }
        if top > vis_bottom {
            self.pan.y -= top - vis_bottom;
        }
    }

    /// Grid layout: fixed columns, row height from the tallest panel.
    fn layout(&mut self) {
        let mut y = px(0.0);
        for row in self.panels.chunks_mut(COLUMNS) {
            let row_height = row
                .iter()
                .map(|panel| panel.size.height)
                .fold(px(0.0), Pixels::max);
            for (column, panel) in row.iter_mut().enumerate() {
                panel.origin = point(px((PANEL_W + GAP) * column as f32), y);
            }
            y += row_height + px(GAP);
        }
    }

    fn panel_bounds(&self, index: usize, canvas_origin: Point<Pixels>) -> Bounds<Pixels> {
        let panel = &self.panels[index];
        Bounds {
            origin: canvas_origin + self.pan + panel.origin * self.zoom,
            size: panel.size.map(|length| length * self.zoom),
        }
    }

    fn to_panel(&self, panel_bounds: Bounds<Pixels>, position: Point<Pixels>) -> Point<Pixels> {
        (position - panel_bounds.origin) / self.zoom
    }

    fn panel_at(&self, canvas_origin: Point<Pixels>, position: Point<Pixels>) -> Option<usize> {
        (0..self.panels.len()).rev().find(|&index| {
            self.panels[index].window.is_some()
                && self.panel_bounds(index, canvas_origin).contains(&position)
        })
    }

    /// Opens panels near the viewport and closes panels far from it.
    fn sync_visibility(
        &mut self,
        viewport: Size<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keep = Bounds {
            origin: point(px(-CULL_MARGIN), px(-CULL_MARGIN)),
            size: size(
                px(viewport.width.as_f32() + CULL_MARGIN * 2.0),
                px(viewport.height.as_f32() + CULL_MARGIN * 2.0),
            ),
        };
        let mut relayout = false;
        for index in 0..self.panels.len() {
            let visible = self.panel_bounds(index, Point::default()).intersects(&keep);
            match (visible, self.panels[index].window.is_some()) {
                (true, false) => {
                    if self.open_panel(index, window, cx) {
                        relayout = true;
                    }
                }
                (false, true) => self.close_panel(index, cx),
                _ => {}
            }
        }
        if relayout {
            self.layout();
        }
    }

    /// Opens the panel's texture window and sizes it to its content.
    /// Returns whether the measured size differs from the slot's size.
    fn open_panel(&mut self, index: usize, window: &Window, cx: &mut Context<Self>) -> bool {
        let card = self.panels[index].card.clone();
        let guess = self.panels[index].size;
        let opened = cx.open_texture_window(
            TextureWindowOptions {
                size: guess,
                scale_factor: window.scale_factor(),
                ..TextureWindowOptions::default()
            },
            |_, cx| cx.new(|_| card),
        );
        let Ok(handle) = opened else {
            return false;
        };
        self.panels[index].window = Some(handle);
        self.fit_panel(index, cx)
    }

    /// Measures the panel at the column width and resizes its window to fit.
    fn fit_panel(&mut self, index: usize, cx: &mut Context<Self>) -> bool {
        let Some(handle) = self.panels[index].window else {
            return false;
        };
        let handle: AnyWindowHandle = handle.into();
        let measured = handle
            .update(cx, |_, panel_window, cx| {
                let measured = panel_window.measure_root(
                    size(
                        AvailableSpace::Definite(px(PANEL_W)),
                        AvailableSpace::MinContent,
                    ),
                    cx,
                );
                panel_window.resize(measured);
                measured
            })
            .ok();
        let Some(measured) = measured else {
            return false;
        };
        let changed = self.panels[index].size != measured;
        self.panels[index].size = measured;
        changed
    }

    /// Closes a pane for good: removes its slot and reflows the grid.
    /// Re-selecting the commit in the sidebar restores all panes.
    fn close_pane(&mut self, index: usize, cx: &mut Context<Self>) {
        self.close_panel(index, cx);
        self.hover = None;
        self.focused = None;
        self.maximized = self.maximized.and_then(|(i, pan, zoom)| match i.cmp(&index) {
            std::cmp::Ordering::Equal => None,
            std::cmp::Ordering::Greater => Some((i - 1, pan, zoom)),
            std::cmp::Ordering::Less => Some((i, pan, zoom)),
        });
        self.panels.remove(index);
        self.layout();
    }

    /// Maximise/restore: fit the pane to the viewport and center it;
    /// toggling again returns to the previous pan/zoom.
    fn toggle_maximize(&mut self, index: usize, viewport: Size<Pixels>) {
        if let Some((i, pan, zoom)) = self.maximized.take() {
            if i == index {
                self.pan = pan;
                self.zoom = zoom;
                return;
            }
        }
        let margin = px(60.0);
        let available_w = viewport.width - px(SIDEBAR_WIDTH) - margin * 2.0;
        let available_h = viewport.height - margin * 2.0;
        let bounds = Bounds {
            origin: self.panels[index].origin,
            size: self.panels[index].size,
        };
        let fit = (available_w / bounds.size.width)
            .min(available_h / bounds.size.height)
            .max(0.05)
            .min(8.0);
        // Center the pane in the area right of the sidebar.
        let view_center = point(
            (px(SIDEBAR_WIDTH) + viewport.width) / 2.0,
            viewport.height / 2.0,
        );
        let pane_center = point(
            bounds.origin.x + bounds.size.width / 2.0,
            bounds.origin.y + bounds.size.height / 2.0,
        );
        self.maximized = Some((index, self.pan, self.zoom));
        self.zoom = fit;
        self.pan = view_center - pane_center * fit;
    }

    fn close_panel(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(handle) = self.panels[index].window.take() {
            let handle: AnyWindowHandle = handle.into();
            handle
                .update(cx, |_, panel_window, _| panel_window.remove_window())
                .ok();
        }
        if self.hover == Some(index) {
            self.hover = None;
        }
        if self.focused == Some(index) {
            self.focused = None;
        }
    }

    /// Click-to-focus: drives the focused panel's active tint.
    fn set_focused(&mut self, index: Option<usize>, cx: &mut Context<Self>) {
        if self.focused == index {
            return;
        }
        for (target, active) in [(self.focused, false), (index, true)] {
            let Some(target) = target else { continue };
            let Some(handle) = self.panels[target].window.clone() else {
                continue;
            };
            let handle: AnyWindowHandle = handle.into();
            handle
                .update(cx, |_, panel_window, cx| {
                    panel_window.set_texture_active(active, cx)
                })
                .ok();
        }
        self.focused = index;
    }

    fn forward(&self, index: usize, input: PlatformInput, cx: &mut App) -> DispatchEventResult {
        let Some(handle) = self.panels[index].window else {
            return DispatchEventResult::default();
        };
        let handle: AnyWindowHandle = handle.into();
        handle
            .update(cx, |_, panel_window, cx| panel_window.dispatch_event(input, cx))
            .ok()
            .unwrap_or_default()
    }

    /// Paints the visible panels onto the canvas and installs the input
    /// routing (mouse events are remapped into panel space and forwarded).
    fn paint(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        for index in 0..self.panels.len() {
            let Some(handle) = self.panels[index].window else {
                continue;
            };
            let panel_bounds = self.panel_bounds(index, bounds.origin);
            if panel_bounds.intersects(&bounds) {
                window.paint_texture_window(&handle.into(), panel_bounds, cx);
            }
        }

        let this = cx.entity().downgrade();
        let canvas_origin = bounds.origin;

        window.on_mouse_event({
            let this = this.clone();
            move |event: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                this.update(cx, |this, cx| {
                    if let Some((start, start_pan)) = this.dragging {
                        this.pan = start_pan + (event.position - start);
                        this.clamp_pan(window.viewport_size());
                        cx.notify();
                        return;
                    }
                    let hit = this.panel_at(canvas_origin, event.position);
                    if this.hover != hit {
                        if let Some(previous) = this.hover {
                            this.forward(
                                previous,
                                PlatformInput::MouseExited(MouseExitEvent {
                                    position: event.position,
                                    pressed_button: event.pressed_button,
                                    modifiers: event.modifiers,
                                }),
                                cx,
                            );
                        }
                        this.hover = hit;
                    }
                    if let Some(index) = hit {
                        let panel_bounds = this.panel_bounds(index, canvas_origin);
                        let mut event = event.clone();
                        event.position = this.to_panel(panel_bounds, event.position);
                        this.forward(index, PlatformInput::MouseMove(event), cx);
                    }
                })
                .ok();
            }
        });

        window.on_mouse_event({
            let this = this.clone();
            move |event: &MouseDownEvent, phase, _window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                this.update(cx, |this, cx| {
                    if event.button == MouseButton::Middle {
                        this.dragging = Some((event.position, this.pan));
                        return;
                    }
                    // Overlay buttons (close/maximise) handle their own clicks;
                    // don't forward those to the pane underneath.
                    if this.overlay_rects.iter().any(|b| b.contains(&event.position)) {
                        return;
                    }
                    let hit = this.panel_at(canvas_origin, event.position);
                    this.set_focused(hit, cx);
                    let Some(index) = hit else { return };
                    let panel_bounds = this.panel_bounds(index, canvas_origin);
                    let mut event = event.clone();
                    event.position = this.to_panel(panel_bounds, event.position);
                    if !this
                        .forward(index, PlatformInput::MouseDown(event), cx)
                        .propagate
                    {
                        cx.stop_propagation();
                    }
                })
                .ok();
            }
        });

        window.on_mouse_event({
            let this = this.clone();
            move |event: &MouseUpEvent, phase, _window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                this.update(cx, |this, cx| {
                    if event.button == MouseButton::Middle {
                        this.dragging = None;
                        return;
                    }
                    let Some(index) = this.focused else { return };
                    let panel_bounds = this.panel_bounds(index, canvas_origin);
                    let mut event = event.clone();
                    event.position = this.to_panel(panel_bounds, event.position);
                    this.forward(index, PlatformInput::MouseUp(event), cx);
                })
                .ok();
            }
        });

        // Plain scroll zooms, anchored at the cursor; panning is middle-drag.
        window.on_mouse_event({
            move |event: &ScrollWheelEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                this.update(cx, |this, cx| {
                    let delta = event.delta.pixel_delta(px(20.0));
                    let old_zoom = this.zoom;
                    this.zoom = (old_zoom * 1.1f32.powf(delta.y.as_f32() / 20.0)).clamp(0.05, 8.0);
                    let cursor = event.position - canvas_origin;
                    let canvas_point = (cursor - this.pan) / old_zoom;
                    this.pan = cursor - canvas_point * this.zoom;
                    this.clamp_pan(window.viewport_size());
                    cx.notify();
                })
                .ok();
            }
        });
    }
}

impl Render for CanvasWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_visibility(window.viewport_size(), window, cx);
        let open = self.panels.iter().filter(|p| p.window.is_some()).count();
        let total = self.panels.len();
        let commits = self.commits.clone();
        let selected = self.selected.clone();
        let view = cx.entity();
        let this = cx.entity().downgrade();

        // --- left: commit sidebar (virtualized) ---
        // The sidebar is painted after the canvas so panel textures slide
        // underneath it instead of over it (sprites aren't clipped to the
        // canvas element's bounds).
        let sidebar = div()
            .absolute()
            .left_0()
            .top_0()
            .bottom_0()
            .w(px(SIDEBAR_WIDTH))
            .flex()
            .flex_col()
            .bg(rgb(0x181825))
            .border_r_1()
            .border_color(rgb(0x313244))
            .overflow_hidden()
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
                                    .overflow_hidden()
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
                                        move |_: &ClickEvent, _, cx: &mut App| {
                                            view.update(cx, |this, cx| {
                                                this.selected = Some(id.clone());
                                                this.load_commit(&id, cx);
                                                cx.notify();
                                            });
                                        }
                                    })
                                    .child(
                                        div()
                                            .text_xs()
                                            .line_height(px(COMMIT_LINE_HEIGHT))
                                            .text_color(rgb(0x89b4fa))
                                            .truncate()
                                            .child(commit.short.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .line_height(px(COMMIT_LINE_HEIGHT))
                                            .text_color(rgb(0xcdd6f4))
                                            .truncate()
                                            .child(commit.subject.clone()),
                                    )
                            })
                            .collect()
                    }
                })
                .flex_1()),
            );

        // Status chips (top of canvas area, right of the sidebar): panel
        // counts + selected commit.
        let commit_info = self
            .selected
            .as_ref()
            .and_then(|id| self.commits.iter().find(|c| &c.id == id))
            .map(|c| format!("{} · {}", c.short, c.subject));
        let chips = div()
            .absolute()
            .top_2()
            .left(px(SIDEBAR_WIDTH + 16.0))
            .flex()
            .flex_col()
            .items_start()
            .gap_1()
            .child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .bg(rgb(0x313244))
                    .text_xs()
                    .text_color(rgb(0xcdd6f4))
                    .child(format!(
                        "{open}/{total} panels · zoom {:.2} · scroll: zoom · middle-drag: pan · click: focus",
                        self.zoom,
                    )),
            )
            .children(commit_info.map(|info| {
                div()
                    .max_w(px(640.0))
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .bg(rgb(0x1e1e2e))
                    .border_1()
                    .border_color(rgb(0x313244))
                    .text_xs()
                    .text_color(rgb(0xf9e2af))
                    .truncate()
                    .child(info)
            }));

        // --- per-pane overlay buttons: close + maximise/restore ---
        // Host-drawn so they can act on the canvas; their rects are kept
        // for the input handlers to skip forwarding to the panes.
        let viewport = window.viewport_size();
        let viewport_bounds = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: viewport,
        };
        self.overlay_rects.clear();
        let btn = px(18.0);
        let btn_gap = px(2.0);
        let btn_pad = px(5.0);
        let mut overlays = div().absolute().inset_0();
        for index in 0..self.panels.len() {
            if self.panels[index].window.is_none() {
                continue;
            }
            let bounds = self.panel_bounds(index, Point::default());
            if !bounds.intersects(&viewport_bounds) {
                continue;
            }
            let close_x = bounds.right() - btn_pad - btn;
            let max_x = close_x - btn_gap - btn;
            let y = bounds.top() + btn_pad;
            self.overlay_rects.push(Bounds {
                origin: point(max_x, y),
                size: size(btn * 2.0 + btn_gap, btn),
            });
            let maximized = self.maximized.is_some_and(|(i, _, _)| i == index);
            overlays = overlays
                .child(
                    div()
                        .id(SharedString::from(format!("pane-close-{index}")))
                        .absolute()
                        .left(close_x)
                        .top(y)
                        .size(btn)
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .bg(rgb(0x1e1e2e))
                        .border_1()
                        .border_color(rgb(0x313244))
                        .text_color(rgb(0xa6adc8))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(0x45475a)).text_color(rgb(0xcdd6f4)))
                        .child(Icon::new(IconName::Close))
                        .on_click({
                            let view = view.clone();
                            move |_, _, cx: &mut App| {
                                view.update(cx, |this, cx| {
                                    this.close_pane(index, cx);
                                    cx.notify();
                                });
                            }
                        }),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("pane-max-{index}")))
                        .absolute()
                        .left(max_x)
                        .top(y)
                        .size(btn)
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_sm()
                        .bg(rgb(0x1e1e2e))
                        .border_1()
                        .border_color(rgb(0x313244))
                        .text_color(rgb(0xa6adc8))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(0x45475a)).text_color(rgb(0xcdd6f4)))
                        .child(Icon::new(if maximized {
                            IconName::WindowRestore
                        } else {
                            IconName::Maximize
                        }))
                        .on_click({
                            let view = view.clone();
                            move |_, window, cx: &mut App| {
                                let viewport = window.viewport_size();
                                view.update(cx, |this, cx| {
                                    this.toggle_maximize(index, viewport);
                                    cx.notify();
                                });
                            }
                        }),
                );
        }

        // --- the infinite canvas: texture windows composited by paint ---
        // The canvas spans the whole window; the sidebar floats above it.
        let canvas_view = canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                this.update(cx, |this, cx| this.paint(bounds, window, cx))
                    .ok();
            },
        )
        .size_full()
        .bg(rgb(0x11111b));

        let body = div()
            .id("root")
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(rgb(0x11111b))
            .child(canvas_view)
            .child(sidebar)
            .child(overlays)
            .child(chips)
            .when(total == 0, |root| {
                root.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(rgb(0x6c7086))
                        .child("select a commit — its files appear here"),
                )
            });

        // Window dressing: client-side titlebar — drag to move, double-click
        // to zoom, min/max/close buttons (all from the kit's TitleBar).
        div()
            .id("window")
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x11111b))
            .child(
                TitleBar::new().child(
                    div()
                        .text_xs()
                        .text_color(rgb(0xa6adc8))
                        .truncate()
                        .child(self.title.clone()),
                ),
            )
            .child(body)
    }
}
