//! A bevy viewport as a gpui element, rendered on gpui's own wgpu device.
//!
//! Zero-copy: bevy runs headless and adopts the shared `GpuContext`'s
//! device/queue/adapter/instance via `RenderCreation::Manual`; each frame
//! the viewport element resizes bevy's offscreen render target to its
//! painted size, drives one bevy update, and paints the resulting texture
//! view through the fork's `Window::paint_surface` (the `surface_rgba`
//! pipeline). Nothing crosses the CPU.
//!
//! Usage:
//!
//! ```ignore
//! let viewport = Viewport::new(&gpu_context, ViewportOptions::default(), |app| {
//!     app.add_systems(Startup, setup_scene);
//! })?;
//! viewport.on_input(|event| { /* orbit, pick, ... */ });
//!
//! // in Render::render:
//! self.viewport.element()
//! ```
//!
//! The element drives itself: on each paint it resizes the render target
//! to the painted bounds, runs one bevy update, and draws the frame —
//! so a viewport that is not painted (culled, offscreen) costs nothing.
//! Call sites never touch wgpu types.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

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
use gpui::{
    prelude::*,
    px, App, Bounds, Pixels, CursorStyle, DevicePixels, DispatchPhase, Element, ElementId,
    GlobalElementId, Hitbox, HitboxBehavior, InspectorElementId, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Point, ScrollWheelEvent, Style,
    StyleRefinement, Styled, SurfaceSource, Window,
};
use gpui_wgpu::{GpuContext, wgpu};

/// Initial size of the offscreen render target, before the first paint
/// reports the element's real bounds.
const INITIAL_SIZE: (u32, u32) = (320, 220);

/// App-level options. The r600 flags exist for pre-GCN AMD GPUs (Mesa
/// r600, GL-only); on anything modern leave them off.
#[derive(Clone, Copy, Default)]
pub struct ViewportOptions {
    /// Keep pipeline compilation synchronous and ignore SSAO compile
    /// errors. Required on r600 (async compilation deadlocks the GLES
    /// device lock); harmless but slightly slower elsewhere.
    pub r600_compat: bool,
}

/// Input forwarded from the viewport element to the app's handler.
#[derive(Clone, Copy, Debug)]
pub enum InputEvent {
    /// Pointer press inside the viewport.
    DragStart,
    /// Drag movement since the previous event, in logical pixels.
    Drag { dx: f32, dy: f32 },
    /// Pointer release.
    DragEnd,
    /// Scroll over the viewport (gpui pixel-space delta y).
    Scroll { dy: f32 },
}

struct Shared {
    view: RefCell<Option<(wgpu::TextureView, (u32, u32))>>,
    dragging: Cell<bool>,
    last_pos: Cell<Option<Point<Pixels>>>,
    handler: RefCell<Option<Box<dyn Fn(InputEvent) + 'static>>>,
}

struct ViewportCore {
    inner: RefCell<EmbeddedBevy>,
    shared: Rc<Shared>,
}

/// Owns the head bevy app and the paint/input plumbing for one viewport.
#[derive(Clone)]
pub struct Viewport(Rc<ViewportCore>);

impl Viewport {
    /// Builds a head bevy app on the shared device.
    ///
    /// `configure` runs before the first update: add scene systems and
    /// resources there. The `GpuContext` must already be initialised (the
    /// first gpui window's renderer fills it).
    pub fn new(
        gpu_context: &GpuContext,
        options: ViewportOptions,
        configure: impl FnOnce(&mut BevyApp),
    ) -> anyhow::Result<Self> {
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
            .ok_or_else(|| {
                anyhow::anyhow!("GpuContext not initialised: open a gpui window first")
            })?;

        let app = EmbeddedBevy::new(
            device,
            queue,
            adapter_info,
            adapter,
            instance,
            options.r600_compat,
            configure,
        );
        Ok(Viewport(Rc::new(ViewportCore {
            inner: RefCell::new(app),
            shared: Rc::new(Shared {
                view: RefCell::new(None),
                dragging: Cell::new(false),
                last_pos: Cell::new(None),
                handler: RefCell::new(None),
            }),
        })))
    }

    /// Bevy update time from the last painted frame, in milliseconds.
    pub fn last_update_ms(&self) -> f32 {
        self.0.inner.borrow().last_update_ms()
    }

    /// Sets the input handler. Called from the element's paint dispatch;
    /// keep it cheap (update shared state, not the world).
    pub fn on_input(&self, handler: impl Fn(InputEvent) + 'static) {
        *self.0.shared.handler.borrow_mut() = Some(Box::new(handler));
    }

    /// The element to place in the element tree. Defaults to filling its
    /// parent; override via the Styled methods.
    pub fn element(&self) -> ViewportElement {
        ViewportElement {
            viewport: self.clone(),
            style: StyleRefinement::default().w_full().h_full(),
        }
    }

    /// Runs one bevy update manually. Normally not needed: the element
    /// pumps on paint. Exposed for tests and headless use.
    pub fn pump(&self) -> Option<(wgpu::TextureView, (u32, u32))> {
        let mut inner = self.0.inner.borrow_mut();
        let view = inner.update()?;
        let size = inner.target_size();
        Some((view, size))
    }
}

/// The element. Cheap to clone (it shares the [`Viewport`]'s core).
/// Defaults to filling its parent; override with Styled methods.
#[derive(Clone)]
pub struct ViewportElement {
    viewport: Viewport,
    style: StyleRefinement,
}

impl ViewportElement {
    /// Resize to the painted size, drive bevy, refresh the shared view.
    fn pump(&self, bounds: Bounds<Pixels>, window: &Window) {
        let core = &self.viewport.0;
        let scale = window.scale_factor();
        {
            let mut inner = core.inner.borrow_mut();
            let width = (bounds.size.width.as_f32() * scale).floor().max(1.0) as u32;
            let height = (bounds.size.height.as_f32() * scale).floor().max(1.0) as u32;
            inner.resize((width, height));
            if let Some(view) = inner.update() {
                let size = inner.target_size();
                *core.shared.view.borrow_mut() = Some((view, size));
            }
        }
    }

    fn emit(&self, event: InputEvent) {
        if let Some(handler) = self.viewport.0.shared.handler.borrow().as_ref() {
            handler(event);
        }
    }
}

impl Element for ViewportElement {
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
        // Resize to the painted size, drive bevy, take the newest frame.
        self.pump(bounds, window);

        // Cursor: grabbing while dragging, hand while hovering.
        let shared = &self.viewport.0.shared;
        if shared.dragging.get() {
            window.set_cursor_style(CursorStyle::ClosedHand, hitbox);
        } else if hitbox.is_hovered(window) {
            window.set_cursor_style(CursorStyle::OpenHand, hitbox);
        }

        let core = self.viewport.0.clone();
        let down_hitbox = hitbox.clone();
        window.on_mouse_event(
            move |event: &MouseDownEvent, phase, window, _: &mut App| {
                if phase != DispatchPhase::Bubble
                    || event.button != MouseButton::Left
                    || !down_hitbox.is_hovered(window)
                {
                    return;
                }
                core.shared.dragging.set(true);
                core.shared.last_pos.set(Some(event.position));
                if let Some(handler) = core.shared.handler.borrow().as_ref() {
                    handler(InputEvent::DragStart);
                }
            },
        );

        let core = self.viewport.0.clone();
        window.on_mouse_event(
            move |event: &MouseMoveEvent, phase, _: &mut Window, _: &mut App| {
                if phase != DispatchPhase::Capture || !core.shared.dragging.get() {
                    return;
                }
                if let Some(last) = core.shared.last_pos.get() {
                    let dx = (event.position.x - last.x).as_f32();
                    let dy = (event.position.y - last.y).as_f32();
                    core.shared.last_pos.set(Some(event.position));
                    if let Some(handler) = core.shared.handler.borrow().as_ref() {
                        handler(InputEvent::Drag { dx, dy });
                    }
                }
            },
        );

        let core = self.viewport.0.clone();
        window.on_mouse_event(
            move |_event: &MouseUpEvent, phase, _: &mut Window, _: &mut App| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                core.shared.dragging.set(false);
                core.shared.last_pos.set(None);
                if let Some(handler) = core.shared.handler.borrow().as_ref() {
                    handler(InputEvent::DragEnd);
                }
            },
        );

        let core = self.viewport.0.clone();
        let scroll_hitbox = hitbox.clone();
        window.on_mouse_event(
            move |event: &ScrollWheelEvent, phase, window, _: &mut App| {
                if phase != DispatchPhase::Bubble || !scroll_hitbox.is_hovered(window) {
                    return;
                }
                let dy = event.delta.pixel_delta(px(20.0)).y.as_f32();
                if let Some(handler) = core.shared.handler.borrow().as_ref() {
                    handler(InputEvent::Scroll { dy });
                }
            },
        );

        // Paint the newest frame into this element's bounds.
        if let Some((view, (width, height))) = self.viewport.0.shared.view.borrow().clone() {
            window.paint_surface(
                bounds,
                SurfaceSource::Texture {
                    texture_view: view,
                    texture_format: wgpu::TextureFormat::Rgba8UnormSrgb,
                    texture_size: gpui::Size {
                        width: DevicePixels::from(width as i32),
                        height: DevicePixels::from(height as i32),
                    },
                },
            );
        }
    }
}

impl Styled for ViewportElement {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl IntoElement for ViewportElement {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

// ---------------------------------------------------------------------------
// head bevy app on the shared device
// ---------------------------------------------------------------------------

pub struct EmbeddedBevy {
    app: BevyApp,
    target: TargetHandle,
    size: (u32, u32),
    last_update_ms: f32,
}

/// The offscreen image the viewport camera renders into.
#[derive(Resource, Clone)]
struct TargetHandle(Handle<Image>);

impl EmbeddedBevy {
    fn new(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        adapter_info: wgpu::AdapterInfo,
        adapter: wgpu::Adapter,
        instance: wgpu::Instance,
        r600_compat: bool,
        configure: impl FnOnce(&mut BevyApp),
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
                    // backend's device lock. Harmless (slower first frame)
                    // elsewhere.
                    synchronous_pipeline_compilation: r600_compat,
                    ..default()
                })
                .disable::<WinitPlugin>()
                .disable::<bevy::render::pipelined_rendering::PipelinedRenderingPlugin>()
                // The embedding app typically owns logging; bevy's LogPlugin
                // fails to install if a global logger already exists.
                .disable::<bevy::log::LogPlugin>(),
        );

        if r600_compat {
            // r600 GLSL rejects textureGatherOffset on shadow samplers, so
            // SSAO pipelines fail to compile. SSAO is cosmetic; ignore its
            // errors and keep rendering, quit on anything else (default).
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
        }

        // The embedding app's scene systems and resources.
        configure(&mut app);

        // The offscreen target is created before `finish` so the camera
        // attachment system can be registered with everything else.
        let target = create_target(app.world_mut());
        app.add_systems(PostUpdate, attach_target_to_camera);

        // What `App::run` normally does before the first update.
        while app.plugins_state() == PluginsState::Adding {
            bevy::tasks::tick_global_task_pools_on_main_thread();
        }
        app.finish();
        app.cleanup();

        Self { app, target, size: INITIAL_SIZE, last_update_ms: 0.0 }
    }

    /// The render target's current size.
    pub fn target_size(&self) -> (u32, u32) {
        self.size
    }

    /// Duration of the most recent bevy update, in milliseconds.
    pub fn last_update_ms(&self) -> f32 {
        self.last_update_ms
    }

    /// Resizes the offscreen image; bevy recreates the GPU texture on the
    /// next update.
    pub fn resize(&mut self, size: (u32, u32)) {
        let (width, height) = (size.0.max(1), size.1.max(1));
        if (width, height) == self.size {
            return;
        }
        let mut images = self.app.world_mut().resource_mut::<Assets<Image>>();
        let mut image = images.get_mut(&self.target.0).expect("target image exists");
        image.resize(Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        });
        self.size = (width, height);
    }

    /// Runs one bevy frame and returns the render target's texture view.
    pub fn update(&mut self) -> Option<wgpu::TextureView> {
        let start = std::time::Instant::now();
        self.app.update();
        self.last_update_ms = start.elapsed().as_secs_f32() * 1000.0;
        let render_app = self.app.get_sub_app(RenderApp)?;
        let gpu_image = render_app
            .world()
            .get_resource::<RenderAssets<GpuImage>>()?
            .get(self.target.0.id())?;
        // Clone the wgpu view: valid on the shared device, sampled by
        // gpui's surface_rgba pipeline. Bevy recreates it when the image
        // resizes; the caller refreshes the view every frame.
        Some((*gpu_image.texture_view).clone())
    }
}

fn create_target(world: &mut bevy::ecs::world::World) -> TargetHandle {
    let mut image = Image::new_target_texture(
        INITIAL_SIZE.0,
        INITIAL_SIZE.1,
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
    target
}

/// Attaches the offscreen image as every active 3D camera's render target.
/// Runs on `Added<Camera3d>` so cameras spawned at any point get wired up.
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

/// Detects a pre-GCN AMD GPU on the GL backend (Mesa r600, TeraScale
/// family names). R600_COMPAT=1/0 overrides the detection.
pub fn r600_compat() -> bool {
    use std::sync::OnceLock;
    static DETECTED: OnceLock<bool> = OnceLock::new();
    if let Ok(forced) = std::env::var("R600_COMPAT") {
        return forced == "1" || forced.eq_ignore_ascii_case("true");
    }
    *DETECTED.get_or_init(|| {
        // A throwaway headless instance is fine for detection: we only
        // enumerate adapter names, never create devices.
        let instance = gpui_wgpu::WgpuContext::headless_instance();
        const TERASCALE: [&str; 11] = [
            "CEDAR", "PALM", "REDWOOD", "JUNIPER", "CYPRESS", "HEMLOCK", "BARTS", "TURKS",
            "CAICOS", "SUMO", "CAULFIELD",
        ];
        gpui::block_on(instance.enumerate_adapters(wgpu::Backends::GL))
            .iter()
            .any(|adapter| {
                let name = adapter.get_info().name.to_uppercase();
                TERASCALE.iter().any(|family| name.contains(family))
            })
    })
}

// ---------------------------------------------------------------------------
// the canvas view
