//! Bevy viewport rendered on gpui's own wgpu device.
//!
//! Topology:
//!
//!   gpui window/event loop
//!     └─ render: bevy.update() ─► offscreen Image (shared device)
//!                                   └─ GpuImage.texture_view ─► surface() element
//!
//! The bevy renderer adopts the shared context's device/queue/adapter/
//! instance via `RenderCreation::Manual`, so its render target lives on the
//! same device gpui composites with — the frame crosses to gpui as a
//! `TextureView`, never through the CPU. This is the zero-copy variant of
//! r4ai/bevy-gpui (which read back to CPU) and garyttierney/gpui-bevy
//! (whose shared-device plumbing this fork now carries natively).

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
        render_resource::{TextureFormat, TextureUsages},
        settings::RenderCreation,
        texture::GpuImage,
        RenderPlugin,
        RenderApp,
    },
    window::{ExitCondition, WindowPlugin},
    winit::WinitPlugin,
};
use gpui::{
    App, AppContext as _, Application, Bounds, Context, DevicePixels, IntoElement,
    ParentElement as _, Render,
    Size, Styled as _, SurfaceSource, Window, WindowBounds, WindowOptions, div, px, rgb, size,
    surface,
};
use gpui_wgpu::{GpuContext, GpuContextConfig, wgpu};

const VIEWPORT_SIZE: UVec2 = UVec2::new(640, 400);

fn main() {
    let _ = env_logger::try_init();

    // Empty context with the knobs bevy wants: everything the adapter
    // offers, adapter limits, so one device can host both renderers'
    // pipelines (bevy's shaders want more features than gpui's defaults).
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

    Application::with_platform(platform).run(move |cx: &mut App| {
        let bounds = Bounds {
            origin: Default::default(),
            size: size(px(900.0), px(640.0)),
        };
        let window_handle = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |_, cx| {
                    cx.new(|_| ViewportWindow {
                        bevy: None,
                        frame: None,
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

        let bevy = EmbeddedBevy::new(device, queue, adapter_info, adapter, instance);
        window_handle
            .update(cx, |this: &mut ViewportWindow, _window, _cx| {
                this.bevy = Some(bevy);
            })
            .unwrap();

        cx.activate(true);
    });
}

// ---------------------------------------------------------------------------
// gpui side: the window that drives bevy and shows its frame
// ---------------------------------------------------------------------------

struct ViewportWindow {
    bevy: Option<EmbeddedBevy>,
    frame: Option<wgpu::TextureView>,
}

impl Render for ViewportWindow {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // One bevy frame per gpui frame; grab the newest render target view.
        if let Some(bevy) = self.bevy.as_mut() {
            self.frame = bevy.update();
        }
        // Keep painting every frame (the bevy scene is animated).
        window.request_animation_frame();

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .bg(rgb(0x101018))
            .child(
                div()
                    .text_lg()
                    .text_color(rgb(0xf0f0f0))
                    .child("bevy on gpui's device — zero-copy viewport"),
            )
            .child(
                div().text_sm().text_color(rgb(0x909098)).child(
                    "bevy headless renders this cube on the same wgpu device gpui composites with",
                ),
            )
            .child(
                div().flex_1().min_h(px(200.)).child(match &self.frame {
                    Some(view) => surface(SurfaceSource::Texture {
                        texture_view: view.clone(),
                        texture_format: wgpu::TextureFormat::Rgba8UnormSrgb,
                        texture_size: Size {
                            width: DevicePixels::from(VIEWPORT_SIZE.x as i32),
                            height: DevicePixels::from(VIEWPORT_SIZE.y as i32),
                        },
                    })
                    .size_full()
                    .into_any_element(),
                    None => div()
                        .size_full()
                        .bg(rgb(0x282838))
                        .child("bevy warming up…")
                        .into_any_element(),
                }),
            )
    }
}

// ---------------------------------------------------------------------------
// bevy side: headless app on the shared device
// ---------------------------------------------------------------------------

struct EmbeddedBevy {
    app: BevyApp,
    target: TargetHandle,
}

/// The offscreen image the viewport camera renders into, and the resource
/// systems use to attach it to the camera.
#[derive(Resource, Clone)]
struct TargetHandle(Handle<Image>);

impl EmbeddedBevy {
    /// Builds a headless bevy app that renders with gpui's device.
    pub fn new(
        device: Arc<wgpu::Device>,
        queue: Arc<wgpu::Queue>,
        adapter_info: wgpu::AdapterInfo,
        adapter: wgpu::Adapter,
        instance: wgpu::Instance,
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
                    // r600: async pipeline compilation deadlocks the GLES
                    // backend's device lock.
                    synchronous_pipeline_compilation: true,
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
                    ..default()
                })
                // Keep rendering synchronous on the calling thread so
                // `update()` is a plain function call.
                .disable::<WinitPlugin>()
                .disable::<bevy::render::pipelined_rendering::PipelinedRenderingPlugin>()
                // env_logger owns the global logger (r600 debugging); bevy's
                // LogPlugin would fail to install.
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

        app.add_systems(Startup, setup_scene);
        app.add_systems(PostUpdate, attach_target_to_camera);
        app.add_systems(Update, spin_cube);

        // What `App::run` normally does before the first update.
        while app.plugins_state() == PluginsState::Adding {
            bevy::tasks::tick_global_task_pools_on_main_thread();
        }
        app.finish();
        app.cleanup();

        let target = create_target(app.world_mut());
        Self { app, target }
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
        // surface_rgba pipeline. Bevy recreates it only if the image is
        // resized; a stale view here would be a resize bug, not a leak.
        Some((*gpu_image.texture_view).clone())
    }
}

fn create_target(world: &mut World) -> TargetHandle {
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
    target
}

fn setup_scene(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    commands.spawn((
        Camera3d::default(),
        Transform::from_xyz(2.4, 1.8, 2.4).looking_at(Vec3::ZERO, Vec3::Y),
    ));

    commands.spawn((
        DirectionalLight {
            shadow_maps_enabled: false,
            ..default()
        },
        Transform::from_xyz(3.0, 6.0, 2.0).looking_at(Vec3::ZERO, Vec3::Y),
    ));

    // Spinning cube.
    commands.spawn((
        Mesh3d(meshes.add(Cuboid::from_length(1.0))),
        MeshMaterial3d(materials.add(StandardMaterial {
            base_color: Color::srgb(0.9, 0.4, 0.2),
            reflectance: 0.2,
            ..default()
        })),
        SpinningCube,
    ));

    // Ground.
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
