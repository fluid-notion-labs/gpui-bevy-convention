//! An infinite canvas of cards, one of which is a live bevy viewport.
//!
//! The minimal-canvas sibling of the fork's `infinite_canvas` example:
//! cards live in canvas space, are panned (scroll) and zoomed
//! (ctrl+scroll, around the cursor), and each is positioned by simple
//! math — no texture windows, no culling, just layout.
//!
//! The bevy card is the point of the exercise: a headless bevy app
//! rendering on gpui's own wgpu device (see `EmbeddedBevy`), whose frame
//! texture is painted into the card by a custom element. Drag rotates
//! the camera, scroll over the card zooms it, and the bevy render target
//! tracks the card's painted size — zooming the canvas re-renders bevy
//! at the higher resolution.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};

use bevy::{
    app::{App as BevyApp, PluginsState},
    camera::RenderTarget,
    prelude::*,
    render::{
        renderer::{
            RenderAdapter, RenderAdapterInfo, RenderDevice, RenderInstance, RenderQueue,
            WgpuWrapper,
        },
        render_asset::RenderAssets,
        render_resource::{Extent3d, TextureFormat, TextureUsages},
        settings::RenderCreation,
        texture::GpuImage,
        RenderPlugin,
        RenderApp,
    },
    window::{ExitCondition, WindowPlugin},
    winit::WinitPlugin,
};
mod git;

use git::GitLog;

use gpui::{
    prelude::*,
    div, App, AppContext, Application, ClickEvent, SharedString, Bounds, Context, CursorStyle, DevicePixels, DispatchPhase,
    Element, ElementId, GlobalElementId, Hitbox, HitboxBehavior, InspectorElementId, IntoElement,
    LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels,
    Point, Render, ScrollWheelEvent, Size, Style, StyleRefinement, Styled, SurfaceSource, Window,
    WindowBounds, WindowOptions, px, rgb, size,
};
use gpui_wgpu::{GpuContext, GpuContextConfig, wgpu};

const VIEWPORT_SIZE: UVec2 = UVec2::new(320, 220);

fn main() {
    let _ = env_logger::try_init();

    // Empty context with the knobs bevy wants (see EmbeddedBevy::new).
    let config = GpuContextConfig::default()
        .with_all_adapter_features(true)
        .with_constrained_limits(wgpu::Limits {
            // r600: zero storage buffers in the VERTEX stage, but wgpu
            // reports the stage-independent compute/fragment count, so
            // bevy would pick storage bindings and GL rejects the pipeline
            // ("Too many vertex shader storage blocks"). Force 0 so bevy's
            // AVAILABLE_STORAGE_BUFFER_BINDINGS def selects uniform-buffer
            // paths. (Same workaround mbed uses; see research/r600-bevy.)
            max_storage_buffers_per_shader_stage: 0,
            ..Default::default()
        });
    let gpu_context = GpuContext::new(config);
    let platform = gpui_linux::current_platform_with_gpu(gpu_context.clone());

    let shared = Rc::new(ViewportShared::default());
    let self_shared_orbit = shared.orbit.clone();
    let mut selected: Option<String> = None;

    Application::with_platform(platform).run(move |cx: &mut App| {
        let bounds = Bounds {
            origin: Default::default(),
            size: size(px(1100.0), px(750.0)),
        };
        let window_handle = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |_, cx| {
                    cx.new(|_| {
                        let repo_path = std::env::var("REPO_PATH").unwrap_or_else(|_| {
                            "/mnt/data/projects/explorations/vendor/gpui-unofficial".into()
                        });
                        let git = match GitLog::open(std::path::Path::new(&repo_path)) {
                            Ok(mut log) => {
                                let first = log.commits.first().map(|c| c.id.clone());
                                selected = first;
                                Some(log)
                            }
                            Err(error) => {
                                eprintln!("git: {error}");
                                None
                            }
                        };
                        CanvasWindow {
                            bevy: None,
                            shared: shared.clone(),
                            git,
                            selected,
                            pan: Point::new(px(30.0), px(30.0)),
                            zoom: 1.0,
                        }
                    })
                },
            )
            .expect("failed to open window");

        // The renderer filled the shared context during open_window; now
        // hand its device to bevy.
        let (device, queue, adapter_info, adapter, instance) = gpu_context
            .with_context(|c| {
                (
                    c.device.clone(),
                    c.queue.clone(),
                    c.adapter.get_info(),
                    c.adapter.clone(),
                    c.instance.clone(),
                )
            })
            .expect("renderer must fill the shared context");

        let bevy = EmbeddedBevy::new(
            device,
            queue,
            adapter_info,
            adapter,
            instance,
            self_shared_orbit.clone(),
        );
        window_handle
            .update(cx, |this: &mut CanvasWindow, _window, _cx| {
                this.bevy = Some(bevy);
            })
            .unwrap();

        cx.activate(true);
    });
}

// ---------------------------------------------------------------------------
// shared state between the gpui element and the bevy world
// ---------------------------------------------------------------------------

/// Camera orbit parameters, written by mouse input on the card and read by
/// a bevy system each frame.
#[derive(Clone, Copy)]
struct OrbitState {
    yaw: f32,
    pitch: f32,
    distance: f32,
}

impl Default for OrbitState {
    fn default() -> Self {
        Self {
            yaw: -0.7,
            pitch: 0.55,
            distance: 5.0,
        }
    }
}

/// Everything the `BevySurface` element and the view share on the UI thread.
#[derive(Default)]
struct ViewportShared {
    /// Latest bevy frame: (texture view, actual texture size).
    view: RefCell<Option<(wgpu::TextureView, UVec2)>>,
    /// The card's painted bounds from the last frame (logical px, incl. zoom).
    painted_bounds: Cell<Option<Bounds<Pixels>>>,
    orbit: Arc<Mutex<OrbitState>>,
    dragging: Cell<bool>,
    last_pos: Cell<Option<Point<Pixels>>>,
}

impl ViewportShared {
    fn orbit(&self) -> MutexGuard<'_, OrbitState> {
        self.orbit.lock().unwrap()
    }
}

// ---------------------------------------------------------------------------
// the canvas view
// ---------------------------------------------------------------------------

/// Canvas-space card layout: x, y, w, h. The bevy card is bigger and gets
/// the live viewport.
const BEVY_CARD: (f32, f32, f32, f32) = (40.0, 60.0, 520.0, 360.0);
const COMMITS_CARD: (f32, f32, f32, f32) = (600.0, 60.0, 260.0, 520.0);
const DIFF_CARD: (f32, f32, f32, f32) = (900.0, 60.0, 500.0, 620.0);

struct CanvasWindow {
    bevy: Option<EmbeddedBevy>,
    shared: Rc<ViewportShared>,
    git: Option<GitLog>,
    selected: Option<String>,
    pan: Point<Pixels>,
    zoom: f32,
}

impl CanvasWindow {
    fn card_bounds(&self, (x, y, w, h): (f32, f32, f32, f32)) -> Bounds<Pixels> {
        Bounds {
            origin: Point::new(px(x * self.zoom) + self.pan.x, px(y * self.zoom) + self.pan.y),
            size: size(px(w * self.zoom), px(h * self.zoom)),
        }
    }
}

impl Render for CanvasWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Resize bevy's render target to the card's painted size from the
        // previous frame (one frame lag; card sizes only change with the
        // canvas zoom or the window size).
        if let Some(bounds) = self.shared.painted_bounds.get() {
            let scale = window.scale_factor();
            let w = (bounds.size.width.as_f32() * scale).floor().max(1.0) as u32;
            let h = (bounds.size.height.as_f32() * scale).floor().max(1.0) as u32;
            if let Some(bevy) = &mut self.bevy {
                bevy.resize(UVec2::new(w, h));
            }
        }
        // Drive bevy and stash the newest frame for the element to paint.
        if let Some(bevy) = &mut self.bevy {
            if let Some(view) = bevy.update() {
                *self.shared.view.borrow_mut() = Some((view, bevy.target_size()));
            }
        }
        // The scene is animated: keep painting every frame.
        window.request_animation_frame();

        let bevy_screen_bounds = self.card_bounds(BEVY_CARD);

        let mut root = div()
            .id("canvas")
            .size_full()
            .overflow_hidden()
            .bg(rgb(0x11111b))
            // Scroll: ctrl+zoom around cursor, plain scroll pans — except
            // over the bevy card, where plain scroll zooms the camera (the
            // element's own listener handles that).
            .on_scroll_wheel(cx.listener(
                move |this: &mut Self, event: &ScrollWheelEvent, _, cx| {
                    let delta = event.delta.pixel_delta(px(20.0));
                    if event.modifiers.control {
                        let old_zoom = this.zoom;
                        this.zoom =
                            (old_zoom * 1.1f32.powf(delta.y.as_f32() / 20.0)).clamp(0.2, 4.0);
                        let cursor = event.position;
                        let canvas_point = (cursor - this.pan) / old_zoom;
                        this.pan = cursor - canvas_point * this.zoom;
                    } else if bevy_screen_bounds.contains(&event.position) {
                        return; // camera zoom, handled by the element
                    } else {
                        this.pan = this.pan + delta;
                    }
                    cx.notify();
                },
            ));

        // Git history cards: commit list on the left of the diff pane.
        if let Some(log) = self.git.as_ref() {
            let list_bounds = self.card_bounds(COMMITS_CARD);
            let diff_bounds = self.card_bounds(DIFF_CARD);
            let screen_bounds = (list_bounds, diff_bounds);

            // Commit list card.
            let mut items = Vec::new();
            for c in &log.commits {
                let selected = self.selected.as_deref() == Some(c.id.as_str());
                let id = c.id.clone();
                items.push(
                    div()
                        .id(SharedString::from(format!("commit-{}", c.id)))
                        .flex()
                        .flex_col()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .cursor_pointer()
                        .bg(if selected {
                            rgb(0x45475a)
                        } else {
                            rgb(0x1e1e2e)
                        })
                        .hover(move |style| {
                            if selected {
                                style
                            } else {
                                style.bg(rgb(0x313244))
                            }
                        })
                        .on_click({
                            let id = id.clone();
                            cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
                                this.selected = Some(id.clone());
                                cx.notify();
                            })
                        })
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(0x89b4fa))
                                .child(c.short.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(0xcdd6f4))
                                .child(c.subject.clone()),
                        ),
                );
            }
            let _ = screen_bounds;
            root = root
                .child(
                    div()
                        .absolute()
                        .left(list_bounds.origin.x)
                        .top(list_bounds.origin.y)
                        .w(list_bounds.size.width)
                        .h(list_bounds.size.height)
                        .flex()
                        .flex_col()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(0x313244))
                        .bg(rgb(0x181825))
                        .overflow_hidden()
                        .child(
                            div().p_2().child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0xa6adc8))
                                    .child(format!("commits ({})", log.commits.len())),
                            ),
                        )
                        .child(div().id("commit-list").flex_1().min_h_0().overflow_y_scroll().children(items)),
                )
                // Diff card for the selected commit.
                .child({
                    let diff_view = self
                        .git
                        .as_mut()
                        .zip(self.selected.clone())
                        .and_then(|(log, selected)| log.diff(&selected).cloned());
                    let (header, files) = match diff_view {
                        Some(diff) => (
                            format!(
                                "{} · {} · {}",
                                diff.short, diff.subject, diff.author
                            ),
                            diff.files,
                        ),
                        None => ("select a commit".into(), Vec::new()),
                    };
                    let mut content = div()
                        .id("diff-content")
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_2()
                        .overflow_y_scroll();
                    for file in files {
                        content = content.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_0()
                                .pb_2()
                                .border_b_1()
                                .border_color(rgb(0x313244))
                                .child(
                                    div().text_xs().text_color(rgb(0xf9e2af)).child(format!(
                                        "{}  +{} −{}",
                                        file.path, file.added, file.removed
                                    )),
                                )
                                .children(file.lines.iter().map(|(added, text)| {
                                    div()
                                        .text_xs()
                                        .text_color(if *added {
                                            rgb(0xa6e3a1)
                                        } else {
                                            rgb(0xf38ba8)
                                        })
                                        .child(format!(
                                            "{} {text}",
                                            if *added { "+" } else { "-" }
                                        ))
                                }))
                                .when(file.truncated, |card| {
                                    card.child(
                                        div().text_xs().text_color(rgb(0x6c7086)).child("…"),
                                    )
                                }),
                        );
                    }
                    div()
                        .absolute()
                        .left(diff_bounds.origin.x)
                        .top(diff_bounds.origin.y)
                        .w(diff_bounds.size.width)
                        .h(diff_bounds.size.height)
                        .flex()
                        .flex_col()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(0x313244))
                        .bg(rgb(0x181825))
                        .overflow_hidden()
                        .child(
                            div()
                                .px_2()
                                .py_2()
                                .text_xs()
                                .text_color(rgb(0xa6adc8))
                                .child(header),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_h_0()
                                .flex()
                                .flex_col()
                                .overflow_hidden()
                                .child(content.flex_1().min_h_0()),
                        )
                });
        }

        root.child(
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
                    "zoom {:.2} · scroll: pan · ctrl+scroll: zoom · drag card: orbit · scroll card: camera",
                    self.zoom
                )),
        )
    }
}

// ---------------------------------------------------------------------------
// BevySurface: a custom element that paints the bevy frame and handles input
// ---------------------------------------------------------------------------

struct BevySurface {
    shared: Rc<ViewportShared>,
    style: StyleRefinement,
}

impl BevySurface {
    fn source(view: wgpu::TextureView, size: UVec2) -> SurfaceSource {
        SurfaceSource::Texture {
            texture_view: view,
            texture_format: wgpu::TextureFormat::Rgba8UnormSrgb,
            texture_size: Size {
                width: DevicePixels::from(size.x as i32),
                height: DevicePixels::from(size.y as i32),
            },
        }
    }
}

impl Element for BevySurface {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.refine(&self.style);
        let layout_id = window.request_layout(style, [], cx);
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        window.insert_hitbox(bounds, HitboxBehavior::BlockMouse)
    }

    fn paint(
        &mut self,
        _global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        _cx: &mut App,
    ) {
        self.shared.painted_bounds.set(Some(bounds));

        // Cursor: grabbing while orbiting, open hand while hovering.
        if self.shared.dragging.get() {
            window.set_cursor_style(CursorStyle::ClosedHand, hitbox);
        } else if hitbox.is_hovered(window) {
            window.set_cursor_style(CursorStyle::OpenHand, hitbox);
        }

        let shared = self.shared.clone();
        let down_hitbox = hitbox.clone();
        window.on_mouse_event(
            move |event: &MouseDownEvent, phase, window, _: &mut App| {
                if phase != DispatchPhase::Bubble
                    || event.button != MouseButton::Left
                    || !down_hitbox.is_hovered(window)
                {
                    return;
                }
                shared.dragging.set(true);
                shared.last_pos.set(Some(event.position));
            },
        );

        let shared = self.shared.clone();
        window.on_mouse_event(
            move |event: &MouseMoveEvent, phase, _: &mut Window, _: &mut App| {
                if phase != DispatchPhase::Capture || !shared.dragging.get() {
                    return;
                }
                if let Some(last) = shared.last_pos.get() {
                    let dx = (event.position.x - last.x).as_f32();
                    let dy = (event.position.y - last.y).as_f32();
                    let mut orbit = shared.orbit();
                    orbit.yaw -= dx * 0.01;
                    orbit.pitch = (orbit.pitch + dy * 0.01).clamp(-1.45, 1.45);
                }
                shared.last_pos.set(Some(event.position));
            },
        );

        let shared = self.shared.clone();
        window.on_mouse_event(
            move |_event: &MouseUpEvent, phase, _: &mut Window, _: &mut App| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                shared.dragging.set(false);
                shared.last_pos.set(None);
            },
        );

        let shared = self.shared.clone();
        let scroll_hitbox = hitbox.clone();
        window.on_mouse_event(
            move |event: &ScrollWheelEvent, phase, window, _: &mut App| {
                if phase != DispatchPhase::Bubble || !scroll_hitbox.is_hovered(window) {
                    return;
                }
                let delta = event.delta.pixel_delta(px(20.0));
                let mut orbit = shared.orbit();
                let factor = (-delta.y.as_f32() / 300.0).exp();
                orbit.distance = (orbit.distance * factor).clamp(1.5, 30.0);
            },
        );

        // Paint the current bevy frame into this element's bounds.
        if let Some((view, texture_size)) = self.shared.view.borrow().clone() {
            window.paint_surface(bounds, Self::source(view, texture_size));
        }
    }
}

impl IntoElement for BevySurface {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Styled for BevySurface {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

// ---------------------------------------------------------------------------
// bevy side: headless app on the shared device
// ---------------------------------------------------------------------------

struct EmbeddedBevy {
    app: BevyApp,
    target: TargetHandle,
    size: UVec2,
}

/// The offscreen image the viewport camera renders into.
#[derive(Resource, Clone)]
struct TargetHandle(Handle<Image>);

/// Camera orbit, shared with the gpui element.
#[derive(Resource, Clone)]
struct SharedOrbit(Arc<Mutex<OrbitState>>);

impl EmbeddedBevy {
    /// Builds a headless bevy app that renders with gpui's device.
    pub fn new(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        adapter_info: wgpu::AdapterInfo,
        adapter: wgpu::Adapter,
        instance: wgpu::Instance,
        orbit: Arc<Mutex<OrbitState>>,
    ) -> Self {
        let mut app = BevyApp::new();
        app.add_plugins(
            DefaultPlugins
                .set(WindowPlugin {
                    primary_window: None,
                    exit_condition: ExitCondition::DontExit,
                    ..default()
                })
                .set(RenderPlugin {
                    // bevy's RenderDevice holds an owned wgpu::Device; wgpu 29
                    // handle types are cheap internal Arc clones, so this
                    // shares the same underlying device.
                    render_creation: RenderCreation::manual(
                        RenderDevice::from((*device).clone()),
                        RenderQueue(Arc::new(WgpuWrapper::new((*queue).clone()))),
                        RenderAdapterInfo(WgpuWrapper::new(adapter_info)),
                        RenderAdapter(Arc::new(WgpuWrapper::new(adapter))),
                        RenderInstance(Arc::new(WgpuWrapper::new(instance))),
                    ),
                    // r600: async pipeline compilation deadlocks the GLES
                    // backend's device lock.
                    synchronous_pipeline_compilation: true,
                    ..default()
                })
                .disable::<WinitPlugin>()
                .disable::<bevy::render::pipelined_rendering::PipelinedRenderingPlugin>()
                // env_logger owns the global logger; bevy's LogPlugin would
                // fail to install.
                .disable::<bevy::log::LogPlugin>(),
        );

        // r600 GLSL rejects textureGatherOffset on shadow samplers, so SSAO
        // pipelines fail to compile on this GPU. SSAO is cosmetic; ignore
        // its errors and keep rendering. Quit on anything else (default).
        app.insert_resource(bevy::render::error_handler::RenderErrorHandler(
            |error, main_world, _| {
                if error.description.contains("ssao_") {
                    bevy::render::error_handler::RenderErrorPolicy::Ignore
                } else {
                    main_world.write_message(AppExit::error());
                    bevy::render::error_handler::RenderErrorPolicy::StopRendering
                }
            },
        ));

        app.insert_resource(SharedOrbit(orbit));
        app.add_systems(Startup, setup_scene);
        app.add_systems(PostUpdate, attach_target_to_camera);
        app.add_systems(Update, (spin_cube, orbit_camera));

        // What `App::run` normally does before the first update.
        while app.plugins_state() == PluginsState::Adding {
            bevy::tasks::tick_global_task_pools_on_main_thread();
        }
        app.finish();
        app.cleanup();

        let (target, size) = create_target(app.world_mut());
        Self { app, target, size }
    }

    /// The render target's current size.
    pub fn target_size(&self) -> UVec2 {
        self.size
    }

    /// Resizes the offscreen image; bevy recreates the GPU texture on the
    /// next update.
    pub fn resize(&mut self, size: UVec2) {
        let size = size.max(UVec2::ONE);
        if size == self.size {
            return;
        }
        let mut images = self.app.world_mut().resource_mut::<Assets<Image>>();
        let mut image = images.get_mut(&self.target.0).expect("target image exists");
        image.resize(Extent3d {
            width: size.x,
            height: size.y,
            depth_or_array_layers: 1,
        });
        self.size = size;
    }

    /// Runs one bevy frame and returns the render target's texture view.
    pub fn update(&mut self) -> Option<wgpu::TextureView> {
        self.app.update();
        let render_app = self.app.get_sub_app(RenderApp)?;
        let gpu_image = render_app
            .world()
            .get_resource::<RenderAssets<GpuImage>>()?
            .get(self.target.0.id())?;
        // Clone the wgpu view: valid on the shared device, sampled by gpui's
        // surface_rgba pipeline. Bevy recreates it when the image resizes;
        // the caller refreshes the view every frame, so no staleness.
        Some((*gpu_image.texture_view).clone())
    }
}

fn create_target(world: &mut World) -> (TargetHandle, UVec2) {
    let mut image = Image::new_target_texture(
        VIEWPORT_SIZE.x,
        VIEWPORT_SIZE.y,
        // Sampled as-is by gpui's shader: sRGB-encoded bytes pass through
        // unchanged (the surface_rgba pipeline does no color conversion).
        TextureFormat::Rgba8UnormSrgb,
        None,
    );
    // new_target_texture already sets TEXTURE_BINDING | COPY_DST |
    // RENDER_ATTACHMENT; make sure sampling stays available.
    image.texture_descriptor.usage |= TextureUsages::TEXTURE_BINDING;
    let handle = world.resource_mut::<Assets<Image>>().add(image);
    let target = TargetHandle(handle);
    world.insert_resource(target.clone());
    (target, VIEWPORT_SIZE)
}

fn setup_scene(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    commands.spawn((Camera3d::default(), Transform::IDENTITY));
    commands.spawn((
        DirectionalLight {
            shadow_maps_enabled: false,
            ..default()
        },
        Transform::from_xyz(3.0, 6.0, 2.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));
    commands.spawn((
        Mesh3d(meshes.add(Cuboid::from_length(1.0))),
        MeshMaterial3d(materials.add(StandardMaterial {
            base_color: Color::srgb(0.9, 0.4, 0.2),
            reflectance: 0.2,
            ..default()
        })),
        SpinningCube,
    ));
    commands.spawn((
        Mesh3d(meshes.add(Plane3d::default().mesh().size(8.0, 8.0))),
        MeshMaterial3d(materials.add(Color::srgb(0.25, 0.3, 0.35))),
    ));
}

#[derive(Component)]
struct SpinningCube;

fn spin_cube(time: Res<Time>, mut cubes: Query<&mut Transform, With<SpinningCube>>) {
    for mut transform in &mut cubes {
        transform.rotate_y(time.delta_secs() * 1.2);
        transform.rotate_x(time.delta_secs() * 0.6);
    }
}

/// Position the camera from the shared orbit state.
fn orbit_camera(orbit: Res<SharedOrbit>, mut cameras: Query<&mut Transform, With<Camera3d>>) {
    let orbit = orbit.0.lock().unwrap();
    let (sy, cy) = orbit.yaw.sin_cos();
    let (sp, cp) = orbit.pitch.sin_cos();
    let position = Vec3::new(cp * sy, sp, cp * cy) * orbit.distance;
    for mut transform in &mut cameras {
        *transform = Transform::from_translation(position).looking_at(Vec3::ZERO, Vec3::Y);
    }
}

/// Attach the offscreen image as the viewport camera's render target.
fn attach_target_to_camera(
    mut commands: Commands,
    target: Option<Res<TargetHandle>>,
    cameras: Query<(Entity, &Camera), Added<Camera3d>>,
) {
    let Some(target) = target else { return };
    for (entity, camera) in &cameras {
        if camera.is_active {
            commands
                .entity(entity)
                .insert(RenderTarget::Image(target.0.clone().into()));
        }
    }
}
