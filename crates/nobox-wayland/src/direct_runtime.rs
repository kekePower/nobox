//! Explicit direct-session compositor runtime for W4 hardware bring-up.

use std::{
    ffi::OsString,
    io::ErrorKind,
    os::fd::AsFd as _,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use nobox_agent_wire::ErrorCode as AgentErrorCode;
use nobox_config::{Config, OutputTransform, OutputsConfig};
use nobox_runtime::{
    BackendKind, ControlRequest, ControlSender, ControlServer, RunDisposition, SessionRestore,
    SessionSnapshot,
};
use smithay::{
    backend::{
        allocator::{
            Fourcc,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        },
        drm::{
            DrmDevice, DrmDeviceFd, DrmDeviceNotifier, DrmError, DrmEvent, DrmNode, NodeType,
            compositor::{FrameFlags, PrimaryPlaneElement},
            exporter::gbm::{GbmFramebufferExporter, NodeFilter},
            output::{DrmOutput, DrmOutputManager, DrmOutputRenderElements},
        },
        egl::context::ContextPriority,
        input::{
            AbsolutePositionEvent as _, Axis, ButtonState, Device as _, DeviceCapability,
            Event as _, GestureBeginEvent as _, GestureEndEvent as _, GesturePinchUpdateEvent as _,
            GestureSwipeUpdateEvent as _, InputEvent, KeyboardKeyEvent as _, PointerAxisEvent as _,
            PointerButtonEvent as _, PointerMotionEvent as _, TabletToolProximityEvent as _,
            TouchEvent as _,
        },
        libinput::{LibinputInputBackend, LibinputSessionInterface, PointerScrollAxis},
        renderer::{
            Color32F, ImportAll, ImportDma, ImportMem,
            element::{
                Kind,
                memory::MemoryRenderBufferRenderElement,
                render_elements,
                solid::SolidColorRenderElement,
                surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
            },
            gles::{GlesRenderer, GlesTexture},
            multigpu::{GpuManager, gbm::GbmGlesBackend},
        },
        session::{Event as SessionEvent, Session as _, libseat::LibSeatSession},
        udev::{UdevBackend, UdevEvent},
    },
    output::{Mode as OutputMode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::{
        calloop::{
            EventLoop, Interest, LoopHandle, Mode, PostAction,
            channel::{self, Event as ChannelEvent},
            generic::Generic,
        },
        drm::control::{ModeTypeFlags, crtc},
        input::{self as libinput, Libinput},
        rustix::fs::OFlags,
        wayland_server::{Display, DisplayHandle, backend::GlobalId},
    },
    utils::{DeviceFd, Logical, Point, Transform},
    wayland::socket::ListeningSocketSource,
    wayland::{
        dmabuf::DmabufFeedbackBuilder,
        drm_syncobj::{DrmSyncobjState, supports_syncobj_eventfd},
        tablet_manager::TabletDescriptor,
    },
};
use smithay_drm_extras::drm_scanner::{DrmScanEvent, DrmScanner};
use tracing::{debug, info, warn};

use super::{
    Compositor, CompositorOutput, DirectConnector, DirectMode, DirectOutputState, DirectTopology,
    SceneRenderElement, TabletAction, TabletAxes, TabletToolInput, WaylandClientState,
    WaylandError, launch_input_method, service_agent_captures, tablet, validate_socket_name,
    wayland_client_state,
};

type DirectGbmBackend = GbmGlesBackend<GlesRenderer, DrmDeviceFd>;
type DirectGpus = GpuManager<DirectGbmBackend>;
type DirectAllocator = GbmAllocator<DrmDeviceFd>;
type DirectExporter = GbmFramebufferExporter<DrmDeviceFd>;
type DirectDrmOutput = DrmOutput<DirectAllocator, DirectExporter, (), DrmDeviceFd>;
type DirectOutputManager = DrmOutputManager<DirectAllocator, DirectExporter, (), DrmDeviceFd>;

const DRM_HANDOFF_RETRY_INTERVAL: Duration = Duration::from_millis(100);
const DRM_HANDOFF_RETRY_TIMEOUT: Duration = Duration::from_secs(3);
const SESSION_AUTOSTART_READY_TIMEOUT: Duration = Duration::from_secs(5);

render_elements! {
    DirectRenderElement<R> where R: ImportAll + ImportMem;
    Scene=SceneRenderElement<R>,
    Surface=WaylandSurfaceRenderElement<R>,
    Memory=MemoryRenderBufferRenderElement<R>,
    Solid=SolidColorRenderElement,
}

impl<R> std::fmt::Debug for DirectRenderElement<R>
where
    R: smithay::backend::renderer::Renderer + ImportAll + ImportMem,
{
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Scene(_) => formatter.debug_tuple("Scene").finish(),
            Self::Surface(element) => formatter.debug_tuple("Surface").field(element).finish(),
            Self::Memory(element) => formatter.debug_tuple("Memory").field(element).finish(),
            Self::Solid(element) => formatter.debug_tuple("Solid").field(element).finish(),
            Self::_GenericCatcher(_) => unreachable!(),
        }
    }
}

/// Configuration for an explicit unprivileged libseat/DRM session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirectOptions {
    /// Name to create below the validated `XDG_RUNTIME_DIR`.
    pub socket_name: String,
    /// Stop after this many client disconnects; zero runs until requested exit.
    pub exit_after_disconnects: usize,
}

impl Default for DirectOptions {
    fn default() -> Self {
        Self {
            socket_name: format!("nobox-wayland-{}", std::process::id()),
            exit_after_disconnects: 0,
        }
    }
}

/// Result of a completed direct compositor run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirectRunReport {
    /// Wayland socket that was served.
    pub socket_name: OsString,
    /// Number of KMS frames queued successfully.
    pub rendered_frames: usize,
    /// Number of client disconnects observed.
    pub disconnected_clients: usize,
    snapshot: SessionSnapshot,
    disposition: RunDisposition,
}

impl DirectRunReport {
    /// Separates neutral session state from the requested process action.
    #[must_use]
    pub fn into_parts(self) -> (SessionSnapshot, RunDisposition) {
        (self.snapshot, self.disposition)
    }
}

struct DirectBackend {
    session: LibSeatSession,
    libinput: Libinput,
    gpus: DirectGpus,
    node: DrmNode,
    render_node: DrmNode,
    scanner: DrmScanner,
    output_manager: DirectOutputManager,
    outputs: Vec<DirectSurface>,
    active: bool,
    tablet_groups: Vec<TabletDeviceGroup>,
}

#[derive(Debug)]
struct TabletDeviceGroup {
    group: libinput::DeviceGroup,
    members: Vec<String>,
    tablet_id: Option<String>,
    pad_ids: Vec<String>,
}

struct DirectSurface {
    connector: smithay::reexports::drm::control::connector::Info,
    crtc: crtc::Handle,
    output: Output,
    global: GlobalId,
    drm_output: DirectDrmOutput,
    state: DirectOutputState,
    frame: OutputFrame,
}

#[derive(Default)]
struct OutputFrame {
    dirty: bool,
    pending: bool,
    submitted: u64,
    completed: u64,
}

impl OutputFrame {
    fn needs_render(&mut self, scene_changed: bool) -> bool {
        self.dirty |= scene_changed;
        self.ready()
    }

    fn ready(&self) -> bool {
        self.dirty && !self.pending
    }

    fn rendered(&mut self, queued: bool) {
        self.dirty = false;
        self.pending = queued;
        self.submitted += u64::from(queued);
    }

    fn presented(&mut self) {
        self.completed += u64::from(self.pending);
        self.pending = false;
    }
}

struct DirectLoopData {
    loop_handle: LoopHandle<'static, DirectLoopData>,
    compositor: Compositor,
    display_handle: DisplayHandle,
    display_ready: bool,
    rendered_frames: usize,
    fatal_error: Option<String>,
    running: bool,
    reload_requested: bool,
    session_save_requested: bool,
    runtime_control: Option<ControlServer>,
    backend: DirectBackend,
}

#[cfg(feature = "xwayland")]
impl super::xwayland::LoopState for DirectLoopData {
    fn compositor(&mut self) -> &mut Compositor {
        &mut self.compositor
    }
}

#[cfg(feature = "xwayland")]
super::xwayland::impl_loop_handlers!(DirectLoopData);

impl DirectLoopData {
    fn fail(&mut self, error: impl Into<String>) {
        self.fatal_error = Some(error.into());
        self.running = false;
    }

    fn process_pending_dmabuf_imports(&mut self) {
        let mut pending = self.compositor.take_pending_dmabuf_imports();
        if pending.is_empty() {
            return;
        }
        let renderer = self.backend.gpus.single_renderer(&self.backend.render_node);
        let Ok(mut renderer) = renderer else {
            let error = renderer.unwrap_err();
            warn!(%error, count = pending.len(), "rejecting DMA-BUF imports while the renderer is unavailable");
            for import in pending {
                import.notifier.failed();
            }
            return;
        };
        while let Some(import) = pending.pop_front() {
            match renderer.import_dmabuf(&import.dmabuf, None) {
                Ok(_) => {
                    import.dmabuf.set_node(self.backend.render_node);
                    if import.notifier.successful::<Compositor>().is_err() {
                        debug!("DMA-BUF client disappeared before import completion");
                    }
                }
                Err(error) => {
                    warn!(%error, "rejected client DMA-BUF import; compositor remains usable");
                    import.notifier.failed();
                }
            }
        }
    }

    fn process_pending_surface_imports(&mut self) {
        for surface in self.compositor.take_pending_surface_imports() {
            if let Err(error) = self
                .backend
                .gpus
                .early_import(self.backend.render_node, &surface)
            {
                warn!(%error, "client buffer early import failed; omitting it until a later valid commit");
            }
        }
    }

    fn install_pending_syncobj_sources(&mut self) -> Result<(), WaylandError> {
        for pending in self.compositor.take_pending_syncobj_sources() {
            let client = pending.client;
            let display_handle = self.display_handle.clone();
            let active_sources = self.compositor.active_syncobj_sources.clone();
            if let Err(error) =
                self.loop_handle
                    .insert_source(pending.source, move |(), _, data| {
                        active_sources.fetch_sub(1, Ordering::Relaxed);
                        if let Some(client_state) = wayland_client_state(&client) {
                            client_state
                                .compositor_state
                                .blocker_cleared(&mut data.compositor, &display_handle);
                        }
                        Ok(())
                    })
            {
                self.compositor
                    .active_syncobj_sources
                    .fetch_sub(1, Ordering::Relaxed);
                return Err(WaylandError::EventLoop(format!(
                    "could not watch an explicit-sync acquire fence: {error}"
                )));
            }
        }
        Ok(())
    }

    fn render_output(&mut self, output_index: usize) -> Result<bool, WaylandError> {
        let output = self.backend.outputs[output_index].output.clone();
        let geometry = self
            .compositor
            .space
            .output_geometry(&output)
            .ok_or_else(|| WaylandError::Renderer("direct output is not mapped".to_owned()))?;
        let output_scale = output.current_scale().fractional_scale();
        let mut renderer = self
            .backend
            .gpus
            .single_renderer(&self.backend.render_node)
            .map_err(|error| WaylandError::Renderer(error.to_string()))?;
        let mut elements = Vec::new();
        let locked = self.compositor.session_lock_active();
        if locked {
            if let Some(surface) = self.compositor.session_lock_surface_for_output(&output) {
                let lock_elements: Vec<WaylandSurfaceRenderElement<_>> =
                    render_elements_from_surface_tree(
                        &mut renderer,
                        surface.wl_surface(),
                        (0, 0),
                        output_scale,
                        1.0,
                        Kind::Unspecified,
                    );
                elements.extend(lock_elements.into_iter().map(DirectRenderElement::from));
            }
        } else {
            let mut fallback_cursor = false;
            if let Some((surface, location)) = self.compositor.cursor_surface_location() {
                let cursor_location = Point::<i32, Logical>::from((location.x, location.y));
                let local_location =
                    (cursor_location - geometry.loc).to_physical_precise_round(output_scale);
                let cursor_elements: Vec<WaylandSurfaceRenderElement<_>> =
                    render_elements_from_surface_tree(
                        &mut renderer,
                        &surface,
                        local_location,
                        output_scale,
                        1.0,
                        Kind::Cursor,
                    );
                elements.extend(cursor_elements.into_iter().map(DirectRenderElement::from));
            } else if self.compositor.named_cursor_requested() {
                if let Some((buffer, location)) = self.compositor.themed_cursor_image(output_scale)
                {
                    let local_location =
                        (location - geometry.loc.to_f64()).to_physical(output_scale);
                    match MemoryRenderBufferRenderElement::from_buffer(
                        &mut renderer,
                        local_location,
                        &buffer,
                        None,
                        None,
                        None,
                        Kind::Cursor,
                    ) {
                        Ok(element) => elements.push(DirectRenderElement::from(element)),
                        Err(error) => {
                            warn!(%error, "could not upload themed cursor; using fallback");
                            fallback_cursor = true;
                        }
                    }
                } else {
                    fallback_cursor = true;
                }
            }
            if let Some((surface, location)) = self.compositor.dnd_icon_surface_location() {
                let icon_location = Point::<i32, Logical>::from((location.x, location.y));
                let local_location =
                    (icon_location - geometry.loc).to_physical_precise_round(output_scale);
                let icon_elements: Vec<WaylandSurfaceRenderElement<_>> =
                    render_elements_from_surface_tree(
                        &mut renderer,
                        &surface,
                        local_location,
                        output_scale,
                        1.0,
                        Kind::Cursor,
                    );
                elements.extend(icon_elements.into_iter().map(DirectRenderElement::from));
            }
            elements.extend(
                self.compositor
                    .overlay_elements(fallback_cursor)
                    .into_iter()
                    .map(|element| {
                        DirectRenderElement::from(super::solid_for_output(
                            element,
                            geometry.loc,
                            output_scale,
                        ))
                    }),
            );
            elements.extend(
                self.compositor
                    .scene_elements_for_output(&mut renderer, &output)
                    .into_iter()
                    .map(DirectRenderElement::from),
            );
        }
        let result = self.backend.outputs[output_index]
            .drm_output
            .render_frame(
                &mut renderer,
                &elements,
                if locked {
                    Color32F::new(0.0, 0.0, 0.0, 1.0)
                } else {
                    Color32F::new(0.08, 0.10, 0.14, 1.0)
                },
                FrameFlags::DEFAULT,
            )
            .map_err(|error| WaylandError::Renderer(format!("DRM render failed: {error}")))?;
        if result.is_empty {
            return Ok(false);
        }
        if result.needs_sync()
            && let PrimaryPlaneElement::Swapchain(element) = &result.primary_element
        {
            element
                .sync
                .wait()
                .map_err(|error| WaylandError::Renderer(format!("render sync failed: {error}")))?;
        }
        drop(result);
        self.backend.outputs[output_index]
            .drm_output
            .queue_frame(())
            .map_err(|error| WaylandError::Renderer(format!("KMS frame queue failed: {error}")))?;
        self.rendered_frames = self.rendered_frames.saturating_add(1);
        Ok(true)
    }

    fn render(&mut self) -> Result<bool, WaylandError> {
        if !self.backend.active {
            self.compositor.fail_pending_agent_captures(
                AgentErrorCode::Unsupported,
                "capture is unavailable while the direct session is inactive",
            );
            return Ok(false);
        }
        self.compositor.refresh_scene();
        {
            let mut renderer = self
                .backend
                .gpus
                .single_renderer(&self.backend.render_node)
                .map_err(|error| WaylandError::Renderer(error.to_string()))?;
            service_agent_captures::<_, GlesTexture>(&mut renderer, &mut self.compositor);
        }
        let mut rendered = false;
        let scene_changed = std::mem::take(&mut self.compositor.redraw_needed);
        for output_index in 0..self.backend.outputs.len() {
            let frame = &mut self.backend.outputs[output_index].frame;
            if frame.needs_render(scene_changed) {
                let queued = self.render_output(output_index)?;
                self.backend.outputs[output_index].frame.rendered(queued);
                rendered |= queued;
            }
        }
        Ok(rendered)
    }

    fn apply_existing_topology(&mut self, config: &Config) -> Result<(), WaylandError> {
        let inventory = self
            .backend
            .outputs
            .iter()
            .map(|output| DirectConnector {
                name: connector_name(&output.connector),
                modes: output
                    .connector
                    .modes()
                    .iter()
                    .copied()
                    .map(direct_mode)
                    .collect(),
            })
            .collect::<Vec<_>>();
        let topology = DirectTopology::plan(&config.outputs, inventory).map_err(|error| {
            WaylandError::Renderer(format!("output topology reload failed: {error}"))
        })?;
        if topology.outputs.len() != self.backend.outputs.len()
            || topology.outputs.iter().any(|state| {
                !self
                    .backend
                    .outputs
                    .iter()
                    .any(|output| output.output.name() == state.name)
            })
        {
            self.apply_scanned_topology(&config.outputs)?;
            return Ok(());
        }
        if topology.outputs.iter().all(|state| {
            self.backend
                .outputs
                .iter()
                .find(|output| output.output.name() == state.name)
                .is_some_and(|output| output.state == *state)
        }) {
            return Ok(());
        }

        let mut planned = Vec::with_capacity(topology.outputs.len());
        for state in topology.outputs {
            let output_index = self
                .backend
                .outputs
                .iter()
                .position(|output| output.output.name() == state.name)
                .ok_or_else(|| {
                    WaylandError::Renderer(
                        "live connector replacement awaits the hotplug transaction".to_owned(),
                    )
                })?;
            let surface = &self.backend.outputs[output_index];
            let drm_mode = surface
                .connector
                .modes()
                .iter()
                .copied()
                .find(|mode| direct_mode(*mode) == state.mode)
                .ok_or_else(|| {
                    WaylandError::Renderer(format!(
                        "configured mode for {} disappeared before KMS apply",
                        state.name
                    ))
                })?;
            planned.push((output_index, state, drm_mode));
        }

        let mode_changes = planned
            .iter()
            .filter(|(output_index, state, _)| {
                self.backend.outputs[*output_index].state.mode != state.mode
            })
            .map(|(output_index, _, drm_mode)| {
                let old_mode = self.backend.outputs[*output_index]
                    .connector
                    .modes()
                    .iter()
                    .copied()
                    .find(|mode| {
                        direct_mode(*mode) == self.backend.outputs[*output_index].state.mode
                    })
                    .expect("the active DRM mode remains in its connector inventory");
                (*output_index, *drm_mode, old_mode)
            })
            .collect::<Vec<_>>();
        if !mode_changes.is_empty() {
            let backend = &mut self.backend;
            let mut renderer = backend
                .gpus
                .single_renderer(&backend.render_node)
                .map_err(|error| WaylandError::Renderer(error.to_string()))?;
            let elements: DrmOutputRenderElements<_, SolidColorRenderElement> =
                DrmOutputRenderElements::default();
            let mut applied: Vec<(usize, smithay::reexports::drm::control::Mode)> =
                Vec::with_capacity(mode_changes.len());
            for (output_index, new_mode, old_mode) in mode_changes {
                if let Err(error) = backend.outputs[output_index].drm_output.use_mode(
                    new_mode,
                    &mut renderer,
                    &elements,
                ) {
                    let mut rollback_failures = Vec::new();
                    for (applied_index, applied_old_mode) in applied.into_iter().rev() {
                        if let Err(rollback_error) = backend.outputs[applied_index]
                            .drm_output
                            .use_mode(applied_old_mode, &mut renderer, &elements)
                        {
                            rollback_failures.push(rollback_error.to_string());
                        }
                    }
                    let rollback = if rollback_failures.is_empty() {
                        "previous modes restored".to_owned()
                    } else {
                        format!("rollback failures: {}", rollback_failures.join("; "))
                    };
                    return Err(WaylandError::Renderer(format!(
                        "KMS mode candidate failed: {error}; {rollback}"
                    )));
                }
                applied.push((output_index, old_mode));
            }
        }

        let mut compositor_outputs = Vec::with_capacity(planned.len());
        for (output_index, state, drm_mode) in planned {
            let surface = &self.backend.outputs[output_index];
            let wl_mode = OutputMode::from(drm_mode);
            surface.output.change_current_state(
                Some(wl_mode),
                Some(smithay_transform(state.transform)),
                Some(Scale::Fractional(state.scale.factor())),
                Some((state.position.x, state.position.y).into()),
            );
            let logical_size = state.logical_size();
            compositor_outputs.push(CompositorOutput {
                output: surface.output.clone(),
                geometry: nobox_core::Geometry::new(
                    state.position.x,
                    state.position.y,
                    logical_size.0,
                    logical_size.1,
                ),
                primary: state.primary,
                global: Some(surface.global.clone()),
            });
            self.backend.outputs[output_index].state = state;
        }
        self.compositor.replace_outputs(compositor_outputs);
        Ok(())
    }

    fn sync_scene_from_surfaces(&mut self) {
        let outputs = self
            .backend
            .outputs
            .iter()
            .map(|surface| {
                let logical_size = surface.state.logical_size();
                CompositorOutput {
                    output: surface.output.clone(),
                    geometry: nobox_core::Geometry::new(
                        surface.state.position.x,
                        surface.state.position.y,
                        logical_size.0,
                        logical_size.1,
                    ),
                    primary: surface.state.primary,
                    global: Some(surface.global.clone()),
                }
            })
            .collect::<Vec<_>>();
        if !outputs.is_empty() {
            self.compositor.replace_outputs(outputs);
        }
    }

    fn rescan_outputs(&mut self) -> Result<bool, WaylandError> {
        let scan = self
            .backend
            .scanner
            .scan_connectors(self.backend.output_manager.device())
            .map_err(|error| WaylandError::Renderer(format!("connector rescan failed: {error}")))?;
        if scan.connected.is_empty() && scan.disconnected.is_empty() {
            return Ok(false);
        }
        let config = self.compositor.config.outputs.clone();
        self.apply_scanned_topology(&config)
    }

    fn apply_scanned_topology(&mut self, config: &OutputsConfig) -> Result<bool, WaylandError> {
        let connected = self
            .backend
            .scanner
            .crtcs()
            .map(|(connector, crtc)| (connector.clone(), crtc))
            .collect::<Vec<_>>();
        let inventory = connected
            .iter()
            .map(|(connector, _)| DirectConnector {
                name: connector_name(connector),
                modes: connector.modes().iter().copied().map(direct_mode).collect(),
            })
            .collect::<Vec<_>>();
        let connected_names = inventory
            .iter()
            .map(|connector| connector.name.clone())
            .collect::<Vec<_>>();
        let previous_count = self.backend.outputs.len();
        self.backend
            .outputs
            .retain(|output| connector_remains_connected(&output.output.name(), &connected_names));
        if self.backend.outputs.len() != previous_count && !self.backend.outputs.is_empty() {
            self.sync_scene_from_surfaces();
        }
        let topology = DirectTopology::plan(config, inventory)
            .map_err(|error| WaylandError::Renderer(format!("hotplug topology failed: {error}")))?;
        let mut available = connected;
        let mut selected = Vec::with_capacity(topology.outputs.len());
        for state in topology.outputs {
            let connector_index = available
                .iter()
                .position(|(connector, _)| connector_name(connector) == state.name)
                .ok_or_else(|| {
                    WaylandError::Renderer(format!(
                        "hotplug connector {} disappeared during apply",
                        state.name
                    ))
                })?;
            let (connector, crtc) = available.remove(connector_index);
            let drm_mode = connector
                .modes()
                .iter()
                .copied()
                .find(|mode| direct_mode(*mode) == state.mode)
                .ok_or_else(|| {
                    WaylandError::Renderer(format!(
                        "hotplug mode for {} disappeared during apply",
                        state.name
                    ))
                })?;
            selected.push(SelectedConnector {
                connector,
                crtc,
                drm_mode,
                state,
            });
        }

        for planned in &selected {
            let Some(existing) = self
                .backend
                .outputs
                .iter()
                .find(|output| output.output.name() == planned.state.name)
            else {
                continue;
            };
            if existing.crtc != planned.crtc
                || existing.state.mode != planned.state.mode
                || existing.state.transform != planned.state.transform
                || existing.state.scale != planned.state.scale
            {
                return Err(WaylandError::Renderer(format!(
                    "hotplug changed the active KMS assignment for {}: active CRTC {:?} {:?}, proposed CRTC {:?} {:?}; rollback support is required",
                    planned.state.name, existing.crtc, existing.state, planned.crtc, planned.state
                )));
            }
        }

        let current_names = self
            .backend
            .outputs
            .iter()
            .map(|output| output.output.name())
            .collect::<Vec<_>>();
        let planned_names = selected
            .iter()
            .map(|planned| planned.state.name.clone())
            .collect::<Vec<_>>();
        let delta = topology_delta(&current_names, &planned_names);
        let additions = selected
            .iter()
            .filter(|planned| delta.added.contains(&planned.state.name))
            .cloned()
            .collect::<Vec<_>>();

        let new_surfaces = (|| {
            let backend = &mut self.backend;
            let mut renderer = backend
                .gpus
                .single_renderer(&backend.render_node)
                .map_err(|error| WaylandError::Renderer(error.to_string()))?;
            let initial_elements: DrmOutputRenderElements<_, SolidColorRenderElement> =
                DrmOutputRenderElements::default();
            let mut surfaces = Vec::with_capacity(additions.len());
            for selected in additions {
                let output = direct_output(&selected);
                let drm_output = backend
                    .output_manager
                    .lock()
                    .initialize_output(
                        selected.crtc,
                        selected.drm_mode,
                        &[selected.connector.handle()],
                        &output,
                        None,
                        &mut renderer,
                        &initial_elements,
                    )
                    .map_err(|error| {
                        WaylandError::Renderer(format!(
                            "hotplug KMS output {} failed: {error}",
                            selected.state.name
                        ))
                    })?;
                surfaces.push((selected, output, drm_output));
            }
            Ok::<_, WaylandError>(surfaces)
        })();
        let new_surfaces = match new_surfaces {
            Ok(surfaces) => surfaces,
            Err(error) => {
                self.sync_scene_from_surfaces();
                return Err(error);
            }
        };
        self.backend
            .outputs
            .retain(|output| !delta.removed.contains(&output.output.name()));
        for (selected, output, drm_output) in new_surfaces {
            let global = output.create_global::<Compositor>(&self.display_handle);
            self.backend.outputs.push(DirectSurface {
                connector: selected.connector,
                crtc: selected.crtc,
                output,
                global,
                drm_output,
                state: selected.state,
                frame: OutputFrame::default(),
            });
        }

        for planned in &selected {
            let output = self
                .backend
                .outputs
                .iter_mut()
                .find(|output| output.output.name() == planned.state.name)
                .expect("planned KMS output was retained or initialized");
            output.connector = planned.connector.clone();
            output.state = planned.state.clone();
            output.output.change_current_state(
                None,
                None,
                None,
                Some((output.state.position.x, output.state.position.y).into()),
            );
        }
        let mut surfaces = std::mem::take(&mut self.backend.outputs);
        for planned in selected {
            let index = surfaces
                .iter()
                .position(|output| output.output.name() == planned.state.name)
                .expect("planned KMS output exists while ordering topology");
            self.backend.outputs.push(surfaces.remove(index));
        }
        self.sync_scene_from_surfaces();
        self.compositor.redraw_needed = true;
        Ok(true)
    }
}

#[derive(Clone)]
struct SelectedConnector {
    connector: smithay::reexports::drm::control::connector::Info,
    crtc: crtc::Handle,
    drm_mode: smithay::reexports::drm::control::Mode,
    state: super::DirectOutputState,
}

#[derive(Debug, Eq, PartialEq)]
struct TopologyDelta {
    removed: Vec<String>,
    added: Vec<String>,
}

fn topology_delta(current: &[String], planned: &[String]) -> TopologyDelta {
    TopologyDelta {
        removed: current
            .iter()
            .filter(|name| !planned.contains(name))
            .cloned()
            .collect(),
        added: planned
            .iter()
            .filter(|name| !current.contains(name))
            .cloned()
            .collect(),
    }
}

fn connector_remains_connected(name: &str, connected_names: &[String]) -> bool {
    connected_names.iter().any(|candidate| candidate == name)
}

/// Runs the explicit direct-session backend with neutral reload and session handoff.
///
/// This function claims the active seat and DRM master. Call it only from the
/// explicit `--tty` path on a disposable or dedicated graphical session.
///
/// # Errors
///
/// Returns an error when libseat, DRM/GBM/GLES, connector selection, input,
/// Wayland dispatch, runtime control, or KMS presentation cannot start.
pub fn run_direct_with_session<G, E, SG, SE, R, RE, S>(
    options: DirectOptions,
    config: Config,
    restore: SessionRestore,
    control_ready: impl FnOnce(ControlSender) -> Result<G, E>,
    session_ready: impl FnOnce(Option<&str>) -> Result<SG, SE>,
    mut reload_config: R,
    mut save_session: S,
) -> Result<DirectRunReport, WaylandError>
where
    E: std::fmt::Display,
    SE: std::fmt::Display,
    R: FnMut() -> Result<Config, RE>,
    RE: std::fmt::Display,
    S: FnMut(&SessionSnapshot) -> bool,
{
    validate_socket_name(&options.socket_name)?;
    super::DirectDiagnostics::inspect().map_err(|error| {
        WaylandError::Initialization(format!("direct prerequisites failed: {error}"))
    })?;

    let mut event_loop = EventLoop::<DirectLoopData>::try_new()
        .map_err(|error| WaylandError::Initialization(error.to_string()))?;
    #[cfg(feature = "xwayland")]
    let mut xwm_event_loop = EventLoop::<Compositor>::try_new()
        .map_err(|error| WaylandError::Initialization(error.to_string()))?;
    let mut display = Display::<Compositor>::new()
        .map_err(|error| WaylandError::Initialization(error.to_string()))?;
    let display_handle = display.handle();
    let disconnected = Arc::new(AtomicUsize::new(0));

    let (mut session, session_notifier) = LibSeatSession::new()
        .map_err(|error| WaylandError::Initialization(format!("libseat failed: {error}")))?;
    let udev = UdevBackend::new(session.seat())
        .map_err(|error| WaylandError::Initialization(format!("udev failed: {error}")))?;
    let (path, node) = udev
        .device_list()
        .filter_map(|(_, path)| {
            DrmNode::from_path(path)
                .ok()
                .map(|node| (path.to_path_buf(), node))
        })
        .next()
        .ok_or_else(|| WaylandError::Initialization("no seat DRM device found".to_owned()))?;
    let fd = session
        .open(
            &path,
            OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
        )
        .map_err(|error| {
            WaylandError::Initialization(format!("libseat DRM open failed: {error}"))
        })?;
    let fd = DrmDeviceFd::new(DeviceFd::from(fd));
    let (drm, drm_notifier) = initialize_drm_device(&fd)?;
    let gbm = GbmDevice::new(fd)
        .map_err(|error| WaylandError::Initialization(format!("GBM failed: {error}")))?;
    let render_node = node
        .node_with_type(NodeType::Render)
        .and_then(|node| node.ok())
        .unwrap_or(node);
    let mut gpus = GpuManager::new(DirectGbmBackend::with_context_priority(
        ContextPriority::High,
    ))
    .map_err(|error| WaylandError::Initialization(format!("GPU manager failed: {error}")))?;
    gpus.as_mut()
        .add_node(render_node, gbm.clone())
        .map_err(|error| WaylandError::Initialization(format!("GLES failed: {error}")))?;

    let mut scanner: DrmScanner = DrmScanner::new();
    let scan = scanner
        .scan_connectors(&drm)
        .map_err(|error| WaylandError::Initialization(format!("connector scan failed: {error}")))?;
    let connected = scan
        .into_iter()
        .filter_map(|event| match event {
            DrmScanEvent::Connected {
                connector,
                crtc: Some(crtc),
            } => Some((connector, crtc)),
            _ => None,
        })
        .collect::<Vec<_>>();
    let inventory = connected
        .iter()
        .map(|(connector, _)| DirectConnector {
            name: connector_name(connector),
            modes: connector.modes().iter().copied().map(direct_mode).collect(),
        })
        .collect::<Vec<_>>();
    let topology = DirectTopology::plan(&config.outputs, inventory).map_err(|error| {
        WaylandError::Initialization(format!("output topology failed: {error}"))
    })?;
    let mut connected = connected;
    let mut selected = Vec::with_capacity(topology.outputs.len());
    for state in topology.outputs {
        let connector_index = connected
            .iter()
            .position(|(connector, _)| connector_name(connector) == state.name)
            .ok_or_else(|| {
                WaylandError::Initialization(format!(
                    "selected connector {} disappeared",
                    state.name
                ))
            })?;
        let (connector, crtc) = connected.remove(connector_index);
        let drm_mode = connector
            .modes()
            .iter()
            .copied()
            .find(|mode| direct_mode(*mode) == state.mode)
            .ok_or_else(|| {
                WaylandError::Initialization(format!(
                    "selected mode for {} disappeared",
                    state.name
                ))
            })?;
        selected.push(SelectedConnector {
            connector,
            crtc,
            drm_mode,
            state,
        });
    }

    let mut prepared_outputs = Vec::with_capacity(selected.len());
    let mut compositor_outputs = Vec::with_capacity(selected.len());
    for selected in selected {
        let output = direct_output(&selected);
        let global = output.create_global::<Compositor>(&display_handle);
        let logical_size = selected.state.logical_size();
        compositor_outputs.push(CompositorOutput {
            output: output.clone(),
            geometry: nobox_core::Geometry::new(
                selected.state.position.x,
                selected.state.position.y,
                logical_size.0,
                logical_size.1,
            ),
            primary: selected.state.primary,
            global: Some(global.clone()),
        });
        prepared_outputs.push((selected, output, global));
    }
    let mut compositor = Compositor::new_with_outputs(
        &display_handle,
        compositor_outputs,
        config,
        options.socket_name.clone().into(),
        restore,
    );

    let allocator = GbmAllocator::new(
        gbm.clone(),
        GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
    );
    let exporter = GbmFramebufferExporter::new(gbm.clone(), NodeFilter::Node(render_node));
    let mut renderer = gpus
        .single_renderer(&render_node)
        .map_err(|error| WaylandError::Initialization(format!("renderer failed: {error}")))?;
    let renderer_formats = renderer
        .as_mut()
        .egl_context()
        .dmabuf_render_formats()
        .iter()
        .copied()
        .collect::<Vec<_>>();
    let mut output_manager = DrmOutputManager::new(
        drm,
        allocator,
        exporter,
        Some(gbm),
        [Fourcc::Abgr8888, Fourcc::Argb8888],
        renderer_formats,
    );
    let initial_elements: DrmOutputRenderElements<_, SolidColorRenderElement> =
        DrmOutputRenderElements::default();
    let mut direct_outputs = Vec::with_capacity(prepared_outputs.len());
    for (selected, output, global) in prepared_outputs {
        let drm_output = output_manager
            .lock()
            .initialize_output(
                selected.crtc,
                selected.drm_mode,
                &[selected.connector.handle()],
                &output,
                None,
                &mut renderer,
                &initial_elements,
            )
            .map_err(|error| {
                WaylandError::Initialization(format!(
                    "KMS output {} failed: {error}",
                    selected.state.name
                ))
            })?;
        direct_outputs.push(DirectSurface {
            connector: selected.connector,
            crtc: selected.crtc,
            output,
            global,
            drm_output,
            state: selected.state,
            frame: OutputFrame::default(),
        });
    }
    let default_feedback =
        DmabufFeedbackBuilder::new(render_node.dev_id(), renderer.dmabuf_formats())
            .build()
            .map_err(|error| {
                WaylandError::Initialization(format!("DMA-BUF feedback failed: {error}"))
            })?;
    let syncobj_device = output_manager.device().device_fd().clone();
    let syncobj_state = supports_syncobj_eventfd(&syncobj_device)
        .then(|| DrmSyncobjState::new::<Compositor>(&display_handle, syncobj_device));
    compositor.enable_direct_buffer_protocols(&default_feedback, syncobj_state);
    drop(renderer);

    let mut libinput =
        Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(session.clone().into());
    libinput
        .udev_assign_seat(&session.seat())
        .map_err(|error| {
            WaylandError::Initialization(format!("libinput seat failed: {error:?}"))
        })?;
    let input_fd = libinput.as_fd().try_clone_to_owned().map_err(|error| {
        WaylandError::Initialization(format!("libinput descriptor clone failed: {error}"))
    })?;

    let mut data = DirectLoopData {
        loop_handle: event_loop.handle(),
        compositor,
        display_handle: display_handle.clone(),
        display_ready: false,
        rendered_frames: 0,
        fatal_error: None,
        running: true,
        reload_requested: false,
        session_save_requested: false,
        runtime_control: None,
        backend: DirectBackend {
            session,
            libinput,
            gpus,
            node,
            render_node,
            scanner,
            output_manager,
            outputs: direct_outputs,
            active: true,
            tablet_groups: Vec::new(),
        },
    };
    #[cfg(feature = "xwayland")]
    super::xwayland::install_selection_bridge(&xwm_event_loop.handle(), &mut data.compositor);
    let mut input_method_process = launch_input_method(
        display_handle.clone(),
        &data.compositor.config.wayland.input_method,
        Arc::clone(&disconnected),
        Arc::clone(&data.compositor.disconnected_client_ids),
        Arc::clone(&data.compositor.client_resource_counts),
    )?;

    let listener = ListeningSocketSource::with_name(&options.socket_name)
        .map_err(|error| WaylandError::Initialization(error.to_string()))?;
    let socket_name = listener.socket_name().to_os_string();
    let client_disconnects = Arc::clone(&disconnected);
    event_loop
        .handle()
        .insert_source(listener, move |stream, _, data| {
            let disconnected_client_ids = Arc::clone(&data.compositor.disconnected_client_ids);
            let client_resource_counts = Arc::clone(&data.compositor.client_resource_counts);
            let client_data = Arc::new(WaylandClientState::new(
                Arc::clone(&client_disconnects),
                disconnected_client_ids,
                client_resource_counts,
                false,
            ));
            match data
                .display_handle
                .insert_client(stream, client_data.clone())
            {
                Ok(client) => client_data.register_resource_counts(client.id()),
                Err(error) => data.fail(format!("could not register Wayland client: {error}")),
            }
        })
        .map_err(|error| WaylandError::Initialization(error.to_string()))?;
    #[cfg(feature = "xwayland")]
    super::xwayland::ensure_running(
        &event_loop.handle(),
        &xwm_event_loop.handle(),
        &mut data,
        &display_handle,
    );
    let (agent_wake, agent_events) = channel::channel();
    event_loop
        .handle()
        .insert_source(agent_events, |event, _, data| {
            if matches!(event, ChannelEvent::Msg(())) {
                data.compositor.drain_agent_traffic();
            }
        })
        .map_err(|error| WaylandError::Initialization(error.to_string()))?;
    data.compositor.install_agent_wake(Arc::new(move || {
        let _ = agent_wake.send(());
    }));
    let _control_guard = insert_runtime_control(&event_loop, &mut data, control_ready)?;
    let mut session_ready = Some(session_ready);
    let mut session_guard = None;
    let session_ready_deadline = Instant::now() + SESSION_AUTOSTART_READY_TIMEOUT;
    let display_fd = display
        .as_fd()
        .try_clone_to_owned()
        .map_err(|error| WaylandError::Initialization(error.to_string()))?;
    event_loop
        .handle()
        .insert_source(
            Generic::new(display_fd, Interest::READ, Mode::Level),
            |_, _, data| {
                data.display_ready = true;
                Ok(PostAction::Continue)
            },
        )
        .map_err(|error| WaylandError::Initialization(error.to_string()))?;
    event_loop
        .handle()
        .insert_source(session_notifier, |event, _, data| match event {
            SessionEvent::PauseSession => {
                data.backend.libinput.suspend();
                data.backend.output_manager.pause();
                data.backend.active = false;
                for output in &mut data.backend.outputs {
                    output.frame.pending = false;
                }
                info!(seat = %data.backend.session.seat(), "direct Wayland session paused");
            }
            SessionEvent::ActivateSession => {
                if let Err(error) = data.backend.libinput.resume() {
                    data.fail(format!("libinput resume failed: {error:?}"));
                    return;
                }
                let activate_result = data.backend.output_manager.lock().activate(true);
                if let Err(error) = activate_result {
                    data.fail(format!("DRM resume failed: {error}"));
                    return;
                }
                data.backend.active = true;
                data.compositor.redraw_needed = true;
                info!(seat = %data.backend.session.seat(), "direct Wayland session resumed");
            }
        })
        .map_err(|error| WaylandError::Initialization(error.to_string()))?;
    event_loop
        .handle()
        .insert_source(drm_notifier, |event, _, data| match event {
            DrmEvent::VBlank(crtc) => {
                let Some(output_index) = data
                    .backend
                    .outputs
                    .iter()
                    .position(|output| output.crtc == crtc)
                else {
                    return;
                };
                if let Err(error) = data.backend.outputs[output_index]
                    .drm_output
                    .frame_submitted()
                {
                    data.fail(format!("KMS frame completion failed: {error}"));
                    return;
                }
                data.backend.outputs[output_index].frame.presented();
                let output = data.backend.outputs[output_index].output.clone();
                data.compositor.finish_frame_callbacks_for_output(&output);
            }
            DrmEvent::Error(error) => data.fail(format!("DRM event failed: {error}")),
        })
        .map_err(|error| WaylandError::Initialization(error.to_string()))?;
    event_loop
        .handle()
        .insert_source(
            Generic::new(input_fd, Interest::READ, Mode::Level),
            |_, _, data| {
                if let Err(error) = data.backend.libinput.dispatch() {
                    data.fail(format!("libinput dispatch failed: {error:?}"));
                    return Ok(PostAction::Continue);
                }
                let events = data.backend.libinput.by_ref().collect::<Vec<_>>();
                for event in events {
                    process_libinput_event(
                        &mut data.compositor,
                        event,
                        &mut data.backend.tablet_groups,
                    );
                    if let Some(vt) = data.compositor.take_vt_switch_request() {
                        match data.backend.session.change_vt(vt) {
                            Ok(()) => info!(vt, "requested direct-session VT switch"),
                            Err(error) => {
                                warn!(vt, ?error, "direct-session VT switch request failed");
                            }
                        }
                    }
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|error| WaylandError::Initialization(error.to_string()))?;
    event_loop
        .handle()
        .insert_source(udev, |event, _, data| {
            let event_kind = match event {
                UdevEvent::Added { .. } => "added",
                UdevEvent::Changed { .. } => "changed",
                UdevEvent::Removed { .. } => "removed",
            };
            match data.rescan_outputs() {
                Ok(true) => info!(event = event_kind, node = %data.backend.node, outputs = data.backend.outputs.len(), "applied DRM hotplug topology"),
                Ok(false) => {}
                Err(error) if data.backend.outputs.is_empty() => {
                    data.fail(format!("DRM hotplug left no usable output: {error}"));
                }
                Err(error) => {
                    warn!(%error, "DRM hotplug candidate rejected; retaining surviving outputs");
                    data.compositor.redraw_needed = true;
                }
            }
        })
        .map_err(|error| WaylandError::Initialization(error.to_string()))?;

    println!("ready: {}", socket_name.to_string_lossy());
    data.render()?;
    let mut dispatches = 0_u64;
    let mut last_stats = Instant::now();
    while data.running {
        event_loop
            .dispatch(Some(Duration::from_millis(16)), &mut data)
            .map_err(|error| WaylandError::EventLoop(error.to_string()))?;
        #[cfg(feature = "xwayland")]
        super::xwayland::ensure_running(
            &event_loop.handle(),
            &xwm_event_loop.handle(),
            &mut data,
            &display_handle,
        );
        #[cfg(feature = "xwayland")]
        xwm_event_loop
            .dispatch(Duration::ZERO, &mut data.compositor)
            .map_err(|error| WaylandError::EventLoop(error.to_string()))?;
        if session_ready.is_some()
            && (!data.compositor.xwayland_start_pending()
                || Instant::now() >= session_ready_deadline)
        {
            if data.compositor.xwayland_start_pending() {
                warn!(
                    timeout_ms = SESSION_AUTOSTART_READY_TIMEOUT.as_millis(),
                    "XWayland was not ready before session autostart; launching native-only"
                );
            }
            let xwayland_display = data.compositor.ready_xwayland_display().map(str::to_owned);
            let ready = session_ready.take().expect("checked above");
            session_guard = Some(
                ready(xwayland_display.as_deref())
                    .map_err(|error| WaylandError::Initialization(error.to_string()))?,
            );
        }
        #[cfg(feature = "xwayland")]
        if data.compositor.xwayland_restart_at.is_some() && data.compositor.xwm.is_some() {
            data.compositor.xwm = None;
            xwm_event_loop = EventLoop::<Compositor>::try_new()
                .map_err(|error| WaylandError::Initialization(error.to_string()))?;
            super::xwayland::install_selection_bridge(
                &xwm_event_loop.handle(),
                &mut data.compositor,
            );
        }
        if data.display_ready {
            data.display_ready = false;
            display
                .dispatch_clients(&mut data.compositor)
                .map_err(|error| WaylandError::EventLoop(error.to_string()))?;
        }
        data.compositor.cleanup_disconnected_selection_owners();
        data.compositor.process_idle_lifecycle();
        data.process_pending_dmabuf_imports();
        data.install_pending_syncobj_sources()?;
        data.process_pending_surface_imports();
        if std::mem::take(&mut data.compositor.reload_requested) {
            data.reload_requested = true;
        }
        if data.compositor.exit_requested {
            data.running = false;
        }
        data.compositor.check_client_liveness();
        let outputs_idle = data
            .backend
            .outputs
            .iter()
            .all(|output| !output.frame.pending);
        if data.reload_requested && outputs_idle {
            data.reload_requested = false;
            match reload_config() {
                Ok(mut config) => {
                    if let Err(error) = data.apply_existing_topology(&config) {
                        warn!(%error, "direct output reload rejected; retaining live topology");
                        config.outputs = data.compositor.config.outputs.clone();
                    }
                    data.compositor.apply_config(config);
                }
                Err(error) => {
                    warn!(%error, "direct Wayland reload rejected; retaining last good configuration")
                }
            }
        }
        data.compositor.sync_agent_events();
        data.compositor.flush_agent_events();
        if !data.reload_requested
            && (data.compositor.redraw_needed
                || (data.backend.active && data.backend.outputs.iter().any(|o| o.frame.ready())))
        {
            data.render()?;
        }
        if tracing::enabled!(target: "nobox_wayland::frame_stats", tracing::Level::DEBUG) {
            dispatches += 1;
            if last_stats.elapsed() >= Duration::from_secs(1) {
                for output in &data.backend.outputs {
                    debug!(target: "nobox_wayland::frame_stats",
                        output = %output.output.name(), dispatches,
                        submitted = output.frame.submitted, completed = output.frame.completed,
                        "direct frame counters");
                }
                last_stats = Instant::now();
            }
        }
        display
            .flush_clients()
            .map_err(|error| WaylandError::EventLoop(error.to_string()))?;
        if let Some(process) = input_method_process.as_mut() {
            process.reap_if_exited();
        }
        if std::mem::take(&mut data.session_save_requested) {
            let snapshot = data.compositor.session_snapshot();
            if !save_session(&snapshot) {
                warn!("external direct Wayland session snapshot failed");
            }
        }
        if let Some(error) = data.fatal_error.take() {
            return Err(WaylandError::EventLoop(error));
        }
        if options.exit_after_disconnects > 0
            && disconnected.load(Ordering::Acquire) >= options.exit_after_disconnects
        {
            break;
        }
    }

    let snapshot = data.compositor.session_snapshot();
    drop(session_guard);
    Ok(DirectRunReport {
        socket_name,
        rendered_frames: data.rendered_frames,
        disconnected_clients: disconnected.load(Ordering::Acquire),
        snapshot,
        disposition: data.compositor.disposition.clone(),
    })
}

fn initialize_drm_device(fd: &DrmDeviceFd) -> Result<(DrmDevice, DrmDeviceNotifier), WaylandError> {
    let started = Instant::now();
    let mut retries = 0_u32;

    loop {
        match DrmDevice::new(fd.clone(), true) {
            Ok(device) => {
                if retries > 0 {
                    info!(
                        retries,
                        elapsed_ms = started.elapsed().as_millis(),
                        "DRM device became available after the display-manager handoff"
                    );
                }
                return Ok(device);
            }
            Err(error)
                if drm_initialization_error_is_temporary(&error)
                    && started.elapsed() < DRM_HANDOFF_RETRY_TIMEOUT =>
            {
                retries = retries.saturating_add(1);
                debug!(
                    retries,
                    error = %error,
                    "waiting for temporary DRM ownership to be released"
                );
                thread::sleep(DRM_HANDOFF_RETRY_INTERVAL);
            }
            Err(error) => {
                return Err(WaylandError::Initialization(format!("DRM failed: {error}")));
            }
        }
    }
}

fn drm_initialization_error_is_temporary(error: &DrmError) -> bool {
    match error {
        DrmError::DeviceInactive | DrmError::DrmMasterFailed => true,
        DrmError::Access(error) => drm_access_error_is_temporary(error.source.kind()),
        _ => false,
    }
}

const fn drm_access_error_is_temporary(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::PermissionDenied
            | ErrorKind::WouldBlock
            | ErrorKind::Interrupted
            | ErrorKind::ResourceBusy
    )
}

fn insert_runtime_control<G, E>(
    event_loop: &EventLoop<'static, DirectLoopData>,
    data: &mut DirectLoopData,
    control_ready: impl FnOnce(ControlSender) -> Result<G, E>,
) -> Result<G, WaylandError>
where
    E: std::fmt::Display,
{
    let (runtime_wake, runtime_events) = channel::channel();
    let runtime_control = ControlServer::bind(BackendKind::Wayland, move || {
        let _ = runtime_wake.send(());
    })?;
    let guard = control_ready(runtime_control.sender())
        .map_err(|error| WaylandError::Initialization(error.to_string()))?;
    data.runtime_control = Some(runtime_control);
    event_loop
        .handle()
        .insert_source(runtime_events, |event, _, data| {
            if !matches!(event, ChannelEvent::Msg(())) {
                return;
            }
            let requests = data
                .runtime_control
                .as_ref()
                .map(|control| control.drain().collect::<Vec<_>>())
                .unwrap_or_default();
            for request in requests {
                match request {
                    ControlRequest::Reload => data.reload_requested = true,
                    ControlRequest::Shutdown => data.running = false,
                    ControlRequest::SaveSession => data.session_save_requested = true,
                }
            }
        })
        .map_err(|error| WaylandError::Initialization(error.to_string()))?;
    Ok(guard)
}

fn process_input_event(compositor: &mut Compositor, event: InputEvent<LibinputInputBackend>) {
    match event {
        InputEvent::DeviceAdded { device }
            if smithay::backend::input::Device::has_capability(
                &device,
                DeviceCapability::TabletTool,
            ) =>
        {
            compositor.tablet_device_added(device.id(), TabletDescriptor::from(&device));
        }
        InputEvent::DeviceRemoved { device } => {
            compositor.tablet_device_removed(&device.id());
        }
        InputEvent::PointerMotion { event } => {
            compositor.pointer_motion_relative(
                event.delta().x,
                event.delta().y,
                event.delta_unaccel().x,
                event.delta_unaccel().y,
                event.time_msec(),
            );
            compositor.redraw_needed = true;
        }
        InputEvent::PointerMotionAbsolute { event } => {
            let geometry = compositor.primary_output().geometry;
            let size: smithay::utils::Size<i32, Logical> = (
                i32::try_from(geometry.width).unwrap_or(i32::MAX),
                i32::try_from(geometry.height).unwrap_or(i32::MAX),
            )
                .into();
            compositor.pointer_motion(
                f64::from(geometry.x) + event.x_transformed(size.w),
                f64::from(geometry.y) + event.y_transformed(size.h),
                event.time_msec(),
            );
            compositor.redraw_needed = true;
        }
        InputEvent::PointerButton { event } => {
            compositor.pointer_button_code(event.button_code(), event.state(), event.time_msec())
        }
        InputEvent::PointerAxis { event } => {
            let mut frame =
                smithay::input::pointer::AxisFrame::new(event.time_msec()).source(event.source());
            for axis in [Axis::Horizontal, Axis::Vertical] {
                frame = frame.relative_direction(axis, event.relative_direction(axis));
                if let Some(amount) = event.amount(axis) {
                    frame = frame.value(axis, amount);
                }
                if let Some(amount) = event.amount_v120(axis) {
                    frame = frame.v120(axis, amount.round() as i32);
                }
            }
            compositor.pointer_axis(frame);
        }
        InputEvent::GestureSwipeBegin { event } => {
            compositor.pointer_gesture_swipe_begin(event.fingers(), event.time_msec());
        }
        InputEvent::GestureSwipeUpdate { event } => {
            compositor.pointer_gesture_swipe_update(event.delta(), event.time_msec());
        }
        InputEvent::GestureSwipeEnd { event } => {
            compositor.pointer_gesture_swipe_end(event.cancelled(), event.time_msec());
        }
        InputEvent::GesturePinchBegin { event } => {
            compositor.pointer_gesture_pinch_begin(event.fingers(), event.time_msec());
        }
        InputEvent::GesturePinchUpdate { event } => {
            compositor.pointer_gesture_pinch_update(
                event.delta(),
                event.scale(),
                event.rotation(),
                event.time_msec(),
            );
        }
        InputEvent::GesturePinchEnd { event } => {
            compositor.pointer_gesture_pinch_end(event.cancelled(), event.time_msec());
        }
        InputEvent::GestureHoldBegin { event } => {
            compositor.pointer_gesture_hold_begin(event.fingers(), event.time_msec());
        }
        InputEvent::GestureHoldEnd { event } => {
            compositor.pointer_gesture_hold_end(event.cancelled(), event.time_msec());
        }
        InputEvent::TouchDown { event } => {
            let geometry = compositor.primary_output().geometry;
            let size: smithay::utils::Size<i32, Logical> = (
                i32::try_from(geometry.width).unwrap_or(i32::MAX),
                i32::try_from(geometry.height).unwrap_or(i32::MAX),
            )
                .into();
            compositor.touch_down(
                (
                    f64::from(geometry.x) + event.x_transformed(size.w),
                    f64::from(geometry.y) + event.y_transformed(size.h),
                )
                    .into(),
                event.slot(),
                event.time_msec(),
            );
        }
        InputEvent::TouchMotion { event } => {
            let geometry = compositor.primary_output().geometry;
            let size: smithay::utils::Size<i32, Logical> = (
                i32::try_from(geometry.width).unwrap_or(i32::MAX),
                i32::try_from(geometry.height).unwrap_or(i32::MAX),
            )
                .into();
            compositor.touch_motion(
                (
                    f64::from(geometry.x) + event.x_transformed(size.w),
                    f64::from(geometry.y) + event.y_transformed(size.h),
                )
                    .into(),
                event.slot(),
                event.time_msec(),
            );
        }
        InputEvent::TouchUp { event } => {
            compositor.touch_up(event.slot(), event.time_msec());
        }
        InputEvent::TouchCancel { .. } => compositor.touch_cancel(),
        InputEvent::TouchFrame { .. } => compositor.touch_frame(),
        InputEvent::TabletToolAxis { event } => {
            process_tablet_tool_event(compositor, &event, TabletAction::Axis);
        }
        InputEvent::TabletToolProximity { event } => {
            let action = TabletAction::Proximity(event.state());
            process_tablet_tool_event(compositor, &event, action);
        }
        InputEvent::TabletToolTip { event } => {
            let action = TabletAction::Tip(smithay::backend::input::TabletToolTipEvent::tip_state(
                &event,
            ));
            process_tablet_tool_event(compositor, &event, action);
        }
        InputEvent::TabletToolButton { event } => {
            let action = TabletAction::Button {
                button: smithay::backend::input::TabletToolButtonEvent::button(&event),
                state: smithay::backend::input::TabletToolButtonEvent::button_state(&event),
            };
            process_tablet_tool_event(compositor, &event, action);
        }
        InputEvent::Keyboard { event } => {
            compositor.keyboard_keycode(event.key_code(), event.state(), event.time_msec(), true);
        }
        _ => {}
    }
}

fn process_libinput_event(
    compositor: &mut Compositor,
    event: libinput::Event,
    tablet_groups: &mut Vec<TabletDeviceGroup>,
) {
    use libinput::event::{self, EventTrait as _};

    match event {
        libinput::Event::Device(event::DeviceEvent::Added(event)) => {
            let device = event.device();
            tablet_device_added(compositor, &device, tablet_groups);
            process_input_event(compositor, InputEvent::DeviceAdded { device });
        }
        libinput::Event::Device(event::DeviceEvent::Removed(event)) => {
            let device = event.device();
            tablet_device_removed(compositor, &device, tablet_groups);
            process_input_event(compositor, InputEvent::DeviceRemoved { device });
        }
        libinput::Event::Touch(event) => match event {
            event::TouchEvent::Down(event) => {
                process_input_event(compositor, InputEvent::TouchDown { event });
            }
            event::TouchEvent::Motion(event) => {
                process_input_event(compositor, InputEvent::TouchMotion { event });
            }
            event::TouchEvent::Up(event) => {
                process_input_event(compositor, InputEvent::TouchUp { event });
            }
            event::TouchEvent::Cancel(event) => {
                process_input_event(compositor, InputEvent::TouchCancel { event });
            }
            event::TouchEvent::Frame(event) => {
                process_input_event(compositor, InputEvent::TouchFrame { event });
            }
            _ => {}
        },
        libinput::Event::Keyboard(event::KeyboardEvent::Key(event)) => {
            process_input_event(compositor, InputEvent::Keyboard { event });
        }
        libinput::Event::Pointer(event) => match event {
            event::PointerEvent::Motion(event) => {
                process_input_event(compositor, InputEvent::PointerMotion { event });
            }
            event::PointerEvent::MotionAbsolute(event) => {
                process_input_event(compositor, InputEvent::PointerMotionAbsolute { event });
            }
            event::PointerEvent::ScrollWheel(event) => process_input_event(
                compositor,
                InputEvent::PointerAxis {
                    event: PointerScrollAxis::Wheel(event),
                },
            ),
            event::PointerEvent::ScrollFinger(event) => process_input_event(
                compositor,
                InputEvent::PointerAxis {
                    event: PointerScrollAxis::Finger(event),
                },
            ),
            event::PointerEvent::ScrollContinuous(event) => process_input_event(
                compositor,
                InputEvent::PointerAxis {
                    event: PointerScrollAxis::Continuous(event),
                },
            ),
            event::PointerEvent::Button(event) => {
                process_input_event(compositor, InputEvent::PointerButton { event });
            }
            _ => {}
        },
        libinput::Event::Gesture(event) => match event {
            event::GestureEvent::Swipe(event::gesture::GestureSwipeEvent::Begin(event)) => {
                process_input_event(compositor, InputEvent::GestureSwipeBegin { event });
            }
            event::GestureEvent::Swipe(event::gesture::GestureSwipeEvent::Update(event)) => {
                process_input_event(compositor, InputEvent::GestureSwipeUpdate { event });
            }
            event::GestureEvent::Swipe(event::gesture::GestureSwipeEvent::End(event)) => {
                process_input_event(compositor, InputEvent::GestureSwipeEnd { event });
            }
            event::GestureEvent::Pinch(event::gesture::GesturePinchEvent::Begin(event)) => {
                process_input_event(compositor, InputEvent::GesturePinchBegin { event });
            }
            event::GestureEvent::Pinch(event::gesture::GesturePinchEvent::Update(event)) => {
                process_input_event(compositor, InputEvent::GesturePinchUpdate { event });
            }
            event::GestureEvent::Pinch(event::gesture::GesturePinchEvent::End(event)) => {
                process_input_event(compositor, InputEvent::GesturePinchEnd { event });
            }
            event::GestureEvent::Hold(event::gesture::GestureHoldEvent::Begin(event)) => {
                process_input_event(compositor, InputEvent::GestureHoldBegin { event });
            }
            event::GestureEvent::Hold(event::gesture::GestureHoldEvent::End(event)) => {
                process_input_event(compositor, InputEvent::GestureHoldEnd { event });
            }
            _ => {}
        },
        libinput::Event::Tablet(event) => match event {
            event::TabletToolEvent::Axis(event) => {
                process_input_event(compositor, InputEvent::TabletToolAxis { event });
            }
            event::TabletToolEvent::Proximity(event) => {
                process_input_event(compositor, InputEvent::TabletToolProximity { event });
            }
            event::TabletToolEvent::Tip(event) => {
                process_input_event(compositor, InputEvent::TabletToolTip { event });
            }
            event::TabletToolEvent::Button(event) => {
                process_input_event(compositor, InputEvent::TabletToolButton { event });
            }
            _ => {}
        },
        libinput::Event::TabletPad(event) => process_tablet_pad_event(compositor, event),
        libinput::Event::Switch(event::SwitchEvent::Toggle(event)) => {
            process_input_event(compositor, InputEvent::SwitchToggle { event });
        }
        _ => {}
    }
}

fn tablet_device_added(
    compositor: &mut Compositor,
    device: &libinput::Device,
    groups: &mut Vec<TabletDeviceGroup>,
) {
    let id = smithay::backend::input::Device::id(device);
    let group = device.device_group();
    let index = groups
        .iter()
        .position(|candidate| candidate.group == group)
        .unwrap_or_else(|| {
            groups.push(TabletDeviceGroup {
                group,
                members: Vec::new(),
                tablet_id: None,
                pad_ids: Vec::new(),
            });
            groups.len() - 1
        });
    let inventory = &mut groups[index];
    if !inventory.members.contains(&id) {
        inventory.members.push(id.clone());
    }
    if device.has_capability(libinput::DeviceCapability::TabletTool) {
        inventory.tablet_id = Some(id.clone());
    }
    if device.has_capability(libinput::DeviceCapability::TabletPad) {
        if !inventory.pad_ids.contains(&id) {
            inventory.pad_ids.push(id.clone());
        }
        compositor.tablet_pad_added(pad_descriptor(device, inventory.tablet_id.clone()));
    }
    for pad_id in &inventory.pad_ids {
        compositor.tablet_pad_paired(pad_id, inventory.tablet_id.clone());
    }
}

fn tablet_device_removed(
    compositor: &mut Compositor,
    device: &libinput::Device,
    groups: &mut Vec<TabletDeviceGroup>,
) {
    let id = smithay::backend::input::Device::id(device);
    let group = device.device_group();
    let Some(index) = groups.iter().position(|candidate| candidate.group == group) else {
        return;
    };
    if groups[index].pad_ids.iter().any(|pad| pad == &id) {
        compositor.tablet_pad_removed(&id);
        groups[index].pad_ids.retain(|pad| pad != &id);
    }
    if groups[index].tablet_id.as_deref() == Some(id.as_str()) {
        groups[index].tablet_id = None;
        for pad_id in &groups[index].pad_ids {
            compositor.tablet_pad_paired(pad_id, None);
        }
    }
    groups[index].members.retain(|member| member != &id);
    if groups[index].members.is_empty() {
        groups.remove(index);
    }
}

fn pad_descriptor(device: &libinput::Device, tablet_id: Option<String>) -> tablet::PadDescriptor {
    let buttons = nonnegative_count(device.tablet_pad_number_of_buttons());
    let rings = nonnegative_count(device.tablet_pad_number_of_rings());
    let strips = nonnegative_count(device.tablet_pad_number_of_strips());
    let group_count = nonnegative_count(device.tablet_pad_number_of_mode_groups());
    let groups = (0..group_count)
        .filter_map(|index| {
            let group = device.tablet_pad_mode_group(index)?;
            Some(tablet::PadGroupDescriptor {
                index,
                buttons: (0..buttons)
                    .filter(|button| group.has_button(*button))
                    .collect(),
                rings: (0..rings).filter(|ring| group.has_ring(*ring)).collect(),
                strips: (0..strips)
                    .filter(|strip| group.has_strip(*strip))
                    .collect(),
                modes: group.number_of_modes(),
            })
        })
        .collect();
    tablet::PadDescriptor {
        id: smithay::backend::input::Device::id(device),
        path: smithay::backend::input::Device::syspath(device)
            .map(|path| path.to_string_lossy().into_owned()),
        buttons,
        groups,
        tablet_id,
    }
}

fn nonnegative_count(value: i32) -> u32 {
    u32::try_from(value).unwrap_or_default()
}

fn process_tablet_pad_event(compositor: &mut Compositor, event: libinput::event::TabletPadEvent) {
    use libinput::event::{EventTrait as _, tablet_pad::TabletPadEventTrait as _};
    let id = smithay::backend::input::Device::id(&event.device());
    let event = match event {
        libinput::event::TabletPadEvent::Button(event) => tablet::PadEvent::Button {
            button: event.button_number(),
            state: match event.button_state() {
                libinput::event::tablet_pad::ButtonState::Pressed => ButtonState::Pressed,
                libinput::event::tablet_pad::ButtonState::Released => ButtonState::Released,
            },
            group: event.mode_group().index(),
            mode: event.mode(),
            time: event.time(),
        },
        libinput::event::TabletPadEvent::Ring(event) => tablet::PadEvent::Ring {
            ring: event.number(),
            position: event.position(),
            source: match event.source() {
                libinput::event::tablet_pad::RingAxisSource::Finger => {
                    tablet::PadAxisSource::Finger
                }
                libinput::event::tablet_pad::RingAxisSource::Unknown => {
                    tablet::PadAxisSource::Unknown
                }
            },
            group: event.mode_group().index(),
            mode: event.mode(),
            time: event.time(),
        },
        libinput::event::TabletPadEvent::Strip(event) => tablet::PadEvent::Strip {
            strip: event.number(),
            position: event.position(),
            source: match event.source() {
                libinput::event::tablet_pad::StripAxisSource::Finger => {
                    tablet::PadAxisSource::Finger
                }
                libinput::event::tablet_pad::StripAxisSource::Unknown => {
                    tablet::PadAxisSource::Unknown
                }
            },
            group: event.mode_group().index(),
            mode: event.mode(),
            time: event.time(),
        },
        _ => return,
    };
    compositor.tablet_pad_event(&id, event);
}

fn process_tablet_tool_event<E>(compositor: &mut Compositor, event: &E, action: TabletAction)
where
    E: smithay::backend::input::Event<LibinputInputBackend>
        + smithay::backend::input::TabletToolEvent<LibinputInputBackend>,
{
    let geometry = compositor.primary_output().geometry;
    let size: smithay::utils::Size<i32, Logical> = (
        i32::try_from(geometry.width).unwrap_or(i32::MAX),
        i32::try_from(geometry.height).unwrap_or(i32::MAX),
    )
        .into();
    let location = (
        f64::from(geometry.x) + event.x_transformed(size.w),
        f64::from(geometry.y) + event.y_transformed(size.h),
    )
        .into();
    let axes = TabletAxes {
        pressure: event.pressure_has_changed().then(|| event.pressure()),
        distance: event.distance_has_changed().then(|| event.distance()),
        tilt: event.tilt_has_changed().then(|| event.tilt()),
        rotation: event.rotation_has_changed().then(|| event.rotation()),
        slider: event.slider_has_changed().then(|| event.slider_position()),
        wheel: event
            .wheel_has_changed()
            .then(|| (event.wheel_delta(), event.wheel_delta_discrete())),
    };
    let device = event.device();
    compositor.tablet_tool_event(TabletToolInput {
        device_id: device.id(),
        tablet_descriptor: TabletDescriptor::from(&device),
        tool_descriptor: event.tool(),
        location,
        time: event.time_msec(),
        axes,
        action,
    });
}

fn direct_output(selected: &SelectedConnector) -> Output {
    let wl_mode = OutputMode::from(selected.drm_mode);
    let (physical_width, physical_height) = selected.connector.size().unwrap_or((0, 0));
    let output = Output::new(
        selected.state.name.clone(),
        PhysicalProperties {
            size: (
                i32::try_from(physical_width).unwrap_or(i32::MAX),
                i32::try_from(physical_height).unwrap_or(i32::MAX),
            )
                .into(),
            subpixel: Subpixel::Unknown,
            make: "Unknown".to_owned(),
            model: selected.state.name.clone(),
            serial_number: String::new(),
        },
    );
    for mode in selected.connector.modes().iter().copied() {
        output.add_mode(OutputMode::from(mode));
    }
    let preferred_mode = selected
        .connector
        .modes()
        .iter()
        .copied()
        .find(|mode| mode.mode_type().contains(ModeTypeFlags::PREFERRED))
        .unwrap_or(selected.drm_mode);
    output.set_preferred(OutputMode::from(preferred_mode));
    output.change_current_state(
        Some(wl_mode),
        Some(smithay_transform(selected.state.transform)),
        Some(Scale::Fractional(selected.state.scale.factor())),
        Some((selected.state.position.x, selected.state.position.y).into()),
    );
    output
}

fn connector_name(connector: &smithay::reexports::drm::control::connector::Info) -> String {
    format!(
        "{}-{}",
        connector.interface().as_str(),
        connector.interface_id()
    )
}

fn direct_mode(mode: smithay::reexports::drm::control::Mode) -> DirectMode {
    let wl_mode = OutputMode::from(mode);
    DirectMode {
        width: u32::try_from(wl_mode.size.w).unwrap_or(0),
        height: u32::try_from(wl_mode.size.h).unwrap_or(0),
        refresh_millihz: u32::try_from(wl_mode.refresh).unwrap_or(0),
        preferred: mode.mode_type().contains(ModeTypeFlags::PREFERRED),
    }
}

const fn smithay_transform(transform: OutputTransform) -> Transform {
    match transform {
        OutputTransform::Normal => Transform::Normal,
        OutputTransform::Rotate90 => Transform::_90,
        OutputTransform::Rotate180 => Transform::_180,
        OutputTransform::Rotate270 => Transform::_270,
        OutputTransform::Flipped => Transform::Flipped,
        OutputTransform::Flipped90 => Transform::Flipped90,
        OutputTransform::Flipped180 => Transform::Flipped180,
        OutputTransform::Flipped270 => Transform::Flipped270,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_output_retains_damage_through_an_empty_render_on_its_neighbor() {
        let mut left = OutputFrame::default();
        let mut right = OutputFrame::default();
        left.rendered(true);
        assert!(!left.needs_render(true));
        assert!(right.needs_render(true));
        right.rendered(false);
        left.presented();
        assert!(left.ready());
        assert!(!right.ready());
        left.rendered(true);
        left.presented();
        assert!(!left.ready());
        assert_eq!((left.submitted, left.completed), (2, 2));
        assert_eq!((right.submitted, right.completed), (0, 0));
    }

    #[test]
    fn drm_handoff_retry_is_limited_to_temporary_errors() {
        assert!(drm_initialization_error_is_temporary(
            &DrmError::DrmMasterFailed
        ));
        assert!(drm_initialization_error_is_temporary(
            &DrmError::DeviceInactive
        ));
        assert!(!drm_initialization_error_is_temporary(&DrmError::NoPlane));

        for kind in [
            ErrorKind::PermissionDenied,
            ErrorKind::WouldBlock,
            ErrorKind::Interrupted,
            ErrorKind::ResourceBusy,
        ] {
            assert!(drm_access_error_is_temporary(kind));
        }
        assert!(!drm_access_error_is_temporary(ErrorKind::InvalidInput));
    }

    #[test]
    fn topology_delta_preserves_removal_and_addition_order() {
        let current = vec!["DP-2".to_owned(), "eDP-1".to_owned()];
        let planned = vec!["eDP-1".to_owned(), "HDMI-A-1".to_owned()];
        assert_eq!(
            topology_delta(&current, &planned),
            TopologyDelta {
                removed: vec!["DP-2".to_owned()],
                added: vec!["HDMI-A-1".to_owned()],
            }
        );
        assert_eq!(
            topology_delta(&planned, &planned),
            TopologyDelta {
                removed: Vec::new(),
                added: Vec::new(),
            }
        );
    }

    #[test]
    fn rescan_presence_is_independent_of_crtc_assignment() {
        let connected = vec!["DP-1".to_owned(), "HDMI-A-1".to_owned()];

        assert!(connector_remains_connected("HDMI-A-1", &connected));
        assert!(!connector_remains_connected("DP-2", &connected));
    }
}
