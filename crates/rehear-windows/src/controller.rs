//! Owns both sources and their pipelines and reacts to system events (port of
//! `CaptureController.swift`).
//!
//! Threads:
//!  - **control** (MTA): starts/stops WASAPI streams, handles device changes, sleep and
//!    permissions, so slow driver calls never block the UI;
//!  - **processing**: wakes on a coalescable waitable timer (1 s, 300 ms tolerance;
//!    250 ms while a window is visible) and drains the rings into the pipelines;
//!  - **export** (MTA): builds files from immutable snapshots; never touches capture;
//!  - **disk writer** (in `rehear-core`): moves finished segments to disk.
//!
//! The UI thread is told about changes with `PostMessageW`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rehear_core::codec::Codec;
use rehear_core::constants::POST_SAVE_OVERLAP_SECONDS;
use rehear_core::export::{ExportRequest, ExportResult, Exporter};
use rehear_core::pipeline::{DiskWriter, PipelineStatus, SourcePipeline};
use rehear_core::segment::StorageMode;
use rehear_core::session::SessionStorage;
use rehear_core::{HostClock, SourceKind};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{
    CreateEventW, CreateWaitableTimerExW, SetEvent, SetWaitableTimerEx, WaitForMultipleObjects, INFINITE, TIMER_ALL_ACCESS,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::capture::{self, CaptureError, CaptureEvent, CaptureHandle, CaptureTarget};
use crate::devices::{self, DeviceChange, DeviceEnumerator, InputDevice, NotificationClient};
use crate::log;
use crate::mf::{MfAacCodec, MfSinks};
use crate::util::SendHwnd;

/// Posted to the main window when the capture state changed.
pub const WM_APP_STATE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 10;
/// Posted when an export finished; `LPARAM` owns a `Box<ExportOutcome>`.
pub const WM_APP_EXPORT_DONE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 11;

pub type ExportOutcome = Result<ExportResult, String>;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SourceState {
    #[default]
    Off,
    Starting,
    Running,
    PermissionDenied,
    Unavailable(String),
}

impl SourceState {
    pub fn is_running(&self) -> bool {
        *self == SourceState::Running
    }

    pub fn label(&self) -> String {
        match self {
            SourceState::Off => "Desligado".into(),
            SourceState::Starting => "Iniciando…".into(),
            SourceState::Running => "Gravando".into(),
            SourceState::PermissionDenied => "Bloqueado pela privacidade do Windows".into(),
            SourceState::Unavailable(m) => format!("Indisponível: {m}"),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CaptureSnapshot {
    pub system: SourceState,
    pub microphone: SourceState,
    pub system_status: PipelineStatus,
    pub microphone_status: PipelineStatus,
    pub active_microphone_id: Option<String>,
    pub process_loopback: bool,
    pub input_devices: Vec<InputDevice>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CaptureConfiguration {
    pub enabled: bool,
    pub capture_system: bool,
    pub capture_microphone: bool,
    pub microphone_id: Option<String>,
    pub buffer_seconds: f64,
    pub storage_mode: StorageMode,
    /// Experimental WASAPI process loopback (see `Settings::process_loopback`).
    pub process_loopback: bool,
}

enum Command {
    Apply(CaptureConfiguration),
    Suspend,
    Resume,
    Device(DeviceChange),
    Capture(CaptureEvent),
    RefreshPermissions,
    Shutdown(SyncSender<()>),
}

struct Published {
    system: SourceState,
    microphone: SourceState,
    active_microphone_id: Option<String>,
    process_loopback: bool,
    input_devices: Vec<InputDevice>,
}

struct ExportJob {
    request: ExportRequest,
}

pub struct CaptureController {
    pub clock: HostClock,
    pub storage: SessionStorage,
    pub system: Arc<SourcePipeline>,
    pub microphone: Arc<SourcePipeline>,
    writer: Arc<DiskWriter>,
    control_tx: Sender<Command>,
    export_tx: Mutex<Option<Sender<ExportJob>>>,
    published: Arc<Mutex<Published>>,
    fast_processing: Arc<AtomicBool>,
    processing_stop: OwnedHandle,
    threads: Mutex<Vec<JoinHandle<()>>>,
    exporting: Arc<AtomicBool>,
}

struct OwnedHandle(HANDLE);
unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

impl CaptureController {
    /// Starts the control, processing and export threads. Fails when Media Foundation's
    /// AAC codec is not available.
    pub fn new(storage: SessionStorage, configuration: CaptureConfiguration, notify: SendHwnd) -> Result<Arc<Self>, String> {
        let clock = HostClock::HUNDRED_NANOSECONDS;
        let writer = DiskWriter::new();
        let (control_tx, control_rx) = mpsc::channel::<Command>();
        let published = Arc::new(Mutex::new(Published {
            system: SourceState::Off,
            microphone: SourceState::Off,
            active_microphone_id: None,
            process_loopback: false,
            input_devices: Vec::new(),
        }));

        // The control thread measures the codec (MTA) and builds the pipelines.
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<(Arc<dyn Codec>, Arc<SourcePipeline>, Arc<SourcePipeline>), String>>(1);
        let control = {
            let storage = storage.clone();
            let writer = writer.clone();
            let published = published.clone();
            let control_tx = control_tx.clone();
            let configuration = configuration.clone();
            std::thread::Builder::new()
                .name("rehear-control".into())
                .spawn(move || {
                    unsafe {
                        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    }
                    let codec: Arc<dyn Codec> = match MfAacCodec::new() {
                        Ok(c) => Arc::new(c),
                        Err(e) => {
                            let _ = init_tx.send(Err(e.to_string()));
                            unsafe { CoUninitialize() };
                            return;
                        }
                    };
                    let make = |kind: SourceKind| {
                        Arc::new(SourcePipeline::new(
                            kind,
                            clock,
                            codec.clone(),
                            configuration.buffer_seconds,
                            configuration.storage_mode,
                            Some(storage.directory(kind)),
                            writer.clone(),
                        ))
                    };
                    let system = make(SourceKind::SYSTEM);
                    let microphone = make(SourceKind::MICROPHONE);
                    let _ = init_tx.send(Ok((codec, system.clone(), microphone.clone())));
                    let mut control = Control::new(system, microphone, published, notify, control_tx, configuration);
                    control.run(control_rx);
                    unsafe { CoUninitialize() };
                })
                .map_err(|e| e.to_string())?
        };
        let (codec, system, microphone) = init_rx.recv().map_err(|e| e.to_string())??;

        // Processing thread.
        let processing_stop = OwnedHandle(unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(|e| e.to_string())?);
        let fast_processing = Arc::new(AtomicBool::new(false));
        let processing = {
            let system = system.clone();
            let microphone = microphone.clone();
            let stop = SendHandle(processing_stop.0);
            let fast = fast_processing.clone();
            std::thread::Builder::new()
                .name("rehear-processing".into())
                .spawn(move || processing_loop(system, microphone, stop, fast, notify))
                .map_err(|e| e.to_string())?
        };

        // Export thread.
        let (export_tx, export_rx) = mpsc::channel::<ExportJob>();
        let exporting = Arc::new(AtomicBool::new(false));
        let export = {
            let system = system.clone();
            let microphone = microphone.clone();
            let exporting = exporting.clone();
            std::thread::Builder::new()
                .name("rehear-export".into())
                .spawn(move || export_loop(export_rx, system, microphone, codec, clock, notify, exporting))
                .map_err(|e| e.to_string())?
        };

        Ok(Arc::new(Self {
            clock,
            storage,
            system,
            microphone,
            writer,
            control_tx,
            export_tx: Mutex::new(Some(export_tx)),
            published,
            fast_processing,
            processing_stop,
            threads: Mutex::new(vec![control, processing, export]),
            exporting,
        }))
    }

    /// Never waits for the control thread, so the UI stays responsive.
    pub fn snapshot(&self) -> CaptureSnapshot {
        let p = self.published.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        CaptureSnapshot {
            system: p.system.clone(),
            microphone: p.microphone.clone(),
            system_status: self.system.status(),
            microphone_status: self.microphone.status(),
            active_microphone_id: p.active_microphone_id.clone(),
            process_loopback: p.process_loopback,
            input_devices: p.input_devices.clone(),
        }
    }

    pub fn apply(&self, configuration: CaptureConfiguration) {
        let _ = self.control_tx.send(Command::Apply(configuration));
    }

    /// Stops capture before sleep; the buffer is kept.
    pub fn suspend(&self) {
        let _ = self.control_tx.send(Command::Suspend);
    }

    pub fn resume(&self) {
        let _ = self.control_tx.send(Command::Resume);
    }

    pub fn refresh_permissions(&self) {
        let _ = self.control_tx.send(Command::RefreshPermissions);
    }

    /// Faster status/level refresh while a window is visible.
    pub fn set_ui_visible(&self, visible: bool) {
        self.fast_processing.store(visible, Ordering::Relaxed);
    }

    pub fn clear_buffer(&self) {
        self.system.clear();
        self.microphone.clear();
    }

    pub fn is_exporting(&self) -> bool {
        self.exporting.load(Ordering::Relaxed)
    }

    /// Exports without interrupting capture; the result arrives as `WM_APP_EXPORT_DONE`.
    pub fn export(&self, request: ExportRequest) -> bool {
        if self.exporting.swap(true, Ordering::AcqRel) {
            return false;
        }
        let sent = self.export_tx.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().map(|tx| tx.send(ExportJob { request }).is_ok()).unwrap_or(false);
        if !sent {
            self.exporting.store(false, Ordering::Release);
        }
        sent
    }

    /// Stops everything. Bounded wait so quitting never hangs on a stuck driver.
    pub fn shutdown(&self) {
        let (tx, rx) = mpsc::sync_channel(1);
        if self.control_tx.send(Command::Shutdown(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(3));
        }
        unsafe {
            let _ = SetEvent(self.processing_stop.0);
        }
        self.export_tx.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        let mut threads: Vec<_> = self.threads.lock().unwrap_or_else(std::sync::PoisonError::into_inner).drain(..).collect();
        // [control, processing, export]: a long export (60 min to WAV) must not delay
        // quitting; its thread is left to finish or die with the process.
        let export = threads.pop();
        for t in threads {
            let _ = t.join();
        }
        if !self.exporting.load(Ordering::Acquire) {
            if let Some(t) = export {
                let _ = t.join();
            }
        }
        self.writer.shutdown();
    }
}

struct SendHandle(HANDLE);
unsafe impl Send for SendHandle {}

fn post(notify: SendHwnd, message: u32, lparam: isize) -> bool {
    unsafe { PostMessageW(Some(notify.hwnd()), message, WPARAM(0), LPARAM(lparam)).is_ok() }
}

// MARK: - Processing thread

fn processing_loop(system: Arc<SourcePipeline>, microphone: Arc<SourcePipeline>, stop: SendHandle, fast: Arc<AtomicBool>, notify: SendHwnd) {
    let stop = stop.0;
    let Ok(timer) = (unsafe { CreateWaitableTimerExW(None, PCWSTR::null(), 0, TIMER_ALL_ACCESS.0) }) else {
        log::error!("cannot create processing timer");
        return;
    };
    let timer = OwnedHandle(timer);
    let mut current_fast = None;
    loop {
        let want_fast = fast.load(Ordering::Relaxed);
        if current_fast != Some(want_fast) {
            current_fast = Some(want_fast);
            let period_ms: i32 = if want_fast { 250 } else { 1000 };
            // Relative due time (negative, 100 ns units); generous tolerance lets Windows
            // coalesce this wake-up with others to save energy.
            let due = -(period_ms as i64) * 10_000;
            let tolerance = if want_fast { 50 } else { 300 };
            unsafe {
                let _ = SetWaitableTimerEx(timer.0, &due, period_ms, None, None, None, tolerance);
            }
        }
        let handles = [stop, timer.0];
        let r = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
        if r == WAIT_OBJECT_0 {
            break;
        }
        system.process_pending();
        microphone.process_pending();
        if want_fast {
            post(notify, WM_APP_STATE, 0);
        }
    }
}

// MARK: - Export thread

fn export_loop(
    rx: Receiver<ExportJob>,
    system: Arc<SourcePipeline>,
    microphone: Arc<SourcePipeline>,
    codec: Arc<dyn Codec>,
    clock: HostClock,
    notify: SendHwnd,
    exporting: Arc<AtomicBool>,
) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    for job in rx {
        let mut request = job.request;
        request.not_before = Some(system.discard_floor().max(microphone.discard_floor()));
        let started = Instant::now();
        let result = Exporter::export(&system.snapshot(), &microphone.snapshot(), &request, &clock, &*codec, &MfSinks);
        let outcome: ExportOutcome = match result {
            Ok(r) => {
                // After a successful save, audio older than 3 s before the end of the
                // saved clip is discarded so the next save does not repeat it.
                let cutoff = clock.adding(-POST_SAVE_OVERLAP_SECONDS, r.window_end);
                system.discard_before(cutoff);
                microphone.discard_before(cutoff);
                log::info!("exported {:.1} s in {:?}: {:?}", r.duration, started.elapsed(), r.files);
                Ok(r)
            }
            Err(e) => {
                log::warning!("export failed: {e}");
                Err(e.to_string())
            }
        };
        exporting.store(false, Ordering::Release);
        let boxed = Box::into_raw(Box::new(outcome));
        if !post(notify, WM_APP_EXPORT_DONE, boxed as isize) {
            // The window is gone: reclaim the box.
            drop(unsafe { Box::from_raw(boxed) });
        }
    }
    unsafe { CoUninitialize() };
}

// MARK: - Control thread

struct Control {
    system_pipeline: Arc<SourcePipeline>,
    microphone_pipeline: Arc<SourcePipeline>,
    published: Arc<Mutex<Published>>,
    notify: SendHwnd,
    control_tx: Sender<Command>,
    configuration: CaptureConfiguration,
    suspended: bool,
    devices: Option<DeviceEnumerator>,
    notification_client: Option<windows::Win32::Media::Audio::IMMNotificationClient>,
    system: Option<CaptureHandle>,
    microphone: Option<CaptureHandle>,
    system_state: SourceState,
    microphone_state: SourceState,
    restart_system_at: Option<Instant>,
    restart_microphone_at: Option<Instant>,
    resume_at: Option<Instant>,
    process_loopback_works: bool,
    capture_tx: Option<Sender<CaptureEvent>>,
}

impl Control {
    fn new(
        system_pipeline: Arc<SourcePipeline>,
        microphone_pipeline: Arc<SourcePipeline>,
        published: Arc<Mutex<Published>>,
        notify: SendHwnd,
        control_tx: Sender<Command>,
        configuration: CaptureConfiguration,
    ) -> Self {
        Self {
            system_pipeline,
            microphone_pipeline,
            published,
            notify,
            control_tx,
            configuration,
            suspended: false,
            devices: None,
            notification_client: None,
            system: None,
            microphone: None,
            system_state: SourceState::Off,
            microphone_state: SourceState::Off,
            restart_system_at: None,
            restart_microphone_at: None,
            resume_at: None,
            process_loopback_works: true,
            capture_tx: None,
        }
    }

    fn run(&mut self, rx: Receiver<Command>) {
        // Capture threads report stream losses through this channel.
        let (capture_tx, capture_rx) = mpsc::channel::<CaptureEvent>();
        let forward = self.control_tx.clone();
        std::thread::Builder::new()
            .name("rehear-capture-events".into())
            .spawn(move || {
                for e in capture_rx {
                    if forward.send(Command::Capture(e)).is_err() {
                        break;
                    }
                }
            })
            .ok();
        self.capture_tx = Some(capture_tx);
        log::info!("control: starting");
        match DeviceEnumerator::new() {
            Ok(d) => {
                log::info!("control: device enumerator ready");
                let (tx, device_rx) = mpsc::channel::<DeviceChange>();
                let client = NotificationClient::create(tx);
                if let Err(e) = d.register(&client) {
                    log::warning!("device notifications unavailable: {e}");
                }
                // Forward device changes into the command channel.
                let control_tx = self.control_tx.clone();
                std::thread::Builder::new()
                    .name("rehear-device-events".into())
                    .spawn(move || {
                        for change in device_rx {
                            if control_tx.send(Command::Device(change)).is_err() {
                                break;
                            }
                        }
                    })
                    .ok();
                self.notification_client = Some(client);
                self.devices = Some(d);
            }
            Err(e) => log::error!("IMMDeviceEnumerator: {e}"),
        }
        self.refresh_device_list();
        log::info!("control: {} input device(s)", self.published.lock().unwrap_or_else(std::sync::PoisonError::into_inner).input_devices.len());
        self.reconcile_system();
        log::info!("control: system source {:?}", self.system_state);
        self.reconcile_microphone(true);
        log::info!("control: microphone source {:?}", self.microphone_state);

        loop {
            let timeout = [self.restart_system_at, self.restart_microphone_at, self.resume_at]
                .into_iter()
                .flatten()
                .min()
                .map(|t| t.saturating_duration_since(Instant::now()))
                .unwrap_or(Duration::from_secs(3600));
            match rx.recv_timeout(timeout) {
                Ok(Command::Shutdown(done)) => {
                    self.stop_system(SourceState::Off);
                    self.stop_microphone(SourceState::Off);
                    if let (Some(d), Some(c)) = (&self.devices, &self.notification_client) {
                        d.unregister(c);
                    }
                    self.notification_client = None;
                    self.devices = None;
                    let _ = done.send(());
                    return;
                }
                Ok(command) => self.handle(command),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            self.run_due_work();
        }
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Apply(new) => {
                let old = std::mem::replace(&mut self.configuration, new.clone());
                if old.buffer_seconds != new.buffer_seconds || old.storage_mode != new.storage_mode {
                    self.system_pipeline.configure(new.buffer_seconds, new.storage_mode);
                    self.microphone_pipeline.configure(new.buffer_seconds, new.storage_mode);
                }
                let system_changed = old.enabled != new.enabled
                    || old.capture_system != new.capture_system
                    || old.process_loopback != new.process_loopback;
                let mic_changed = old.enabled != new.enabled
                    || old.capture_microphone != new.capture_microphone
                    || old.microphone_id != new.microphone_id;
                if system_changed && self.system.is_some() && old.process_loopback != new.process_loopback {
                    self.stop_system(SourceState::Off);
                }
                if system_changed || self.system.is_none() {
                    self.reconcile_system();
                }
                if mic_changed || self.microphone.is_none() {
                    self.reconcile_microphone(mic_changed);
                }
            }
            Command::Suspend => {
                self.suspended = true;
                self.resume_at = None;
                self.stop_system(SourceState::Off);
                self.stop_microphone(SourceState::Off);
                log::info!("suspended for sleep");
            }
            Command::Resume => {
                // Give drivers a moment after wake-up (as on macOS).
                self.resume_at = Some(Instant::now() + Duration::from_millis(1500));
            }
            Command::Device(change) => self.device_changed(change),
            Command::Capture(CaptureEvent::StreamLost { source, reason }) => {
                log::info!("{source}: restarting after stream loss ({reason})");
                if source == SourceKind::SYSTEM.id {
                    self.schedule_system_restart();
                } else {
                    self.schedule_microphone_restart();
                }
            }
            Command::RefreshPermissions => {
                self.refresh_device_list();
                self.reconcile_microphone(false);
            }
            Command::Shutdown(_) => unreachable!(),
        }
    }

    fn run_due_work(&mut self) {
        let now = Instant::now();
        if self.resume_at.is_some_and(|t| t <= now) {
            self.resume_at = None;
            self.suspended = false;
            log::info!("resumed after sleep");
            self.refresh_device_list();
            self.reconcile_system();
            self.reconcile_microphone(true);
        }
        if self.restart_system_at.is_some_and(|t| t <= now) {
            self.restart_system_at = None;
            if let Some(h) = self.system.take() {
                h.stop();
                self.system_pipeline.end_run();
            }
            self.reconcile_system();
        }
        if self.restart_microphone_at.is_some_and(|t| t <= now) {
            self.restart_microphone_at = None;
            self.reconcile_microphone(true);
        }
    }

    fn device_changed(&mut self, change: DeviceChange) {
        match change {
            DeviceChange::DefaultOutputChanged => {
                // Process loopback captures every process whatever the device; the
                // endpoint loopback has to follow the new default output.
                if self.system.as_ref().is_some_and(|h| !h.info.process_loopback) {
                    self.schedule_system_restart();
                }
            }
            DeviceChange::DefaultInputChanged => {
                if self.configuration.microphone_id.is_none() {
                    self.schedule_microphone_restart();
                }
            }
            DeviceChange::DevicesChanged => {
                self.refresh_device_list();
                let active = self.microphone.as_ref().and_then(|h| h.info.device_id.clone());
                if let Some(id) = self.configuration.microphone_id.clone() {
                    // The selected microphone came back, or the one in use disappeared.
                    let present = self.devices.as_ref().is_some_and(|d| d.is_active(&id));
                    if present != (active.as_deref() == Some(id.as_str())) {
                        self.schedule_microphone_restart();
                    }
                } else if !self.microphone_state.is_running() {
                    self.schedule_microphone_restart();
                }
                self.notify_state_change();
            }
        }
    }

    fn schedule_system_restart(&mut self) {
        self.restart_system_at = Some(Instant::now() + Duration::from_millis(500));
    }

    fn schedule_microphone_restart(&mut self) {
        self.restart_microphone_at = Some(Instant::now() + Duration::from_millis(500));
    }

    fn refresh_device_list(&mut self) {
        if let Some(d) = &self.devices {
            let list = d.input_devices();
            let mut p = self.published.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if p.input_devices != list {
                p.input_devices = list;
            }
        }
    }

    // MARK: System source

    fn reconcile_system(&mut self) {
        let wanted = self.configuration.enabled && self.configuration.capture_system && !self.suspended;
        if wanted && self.system.is_none() {
            self.start_system();
        } else if !wanted && self.system.is_some() {
            self.stop_system(SourceState::Off);
        } else if !wanted {
            self.set_system_state(SourceState::Off);
        }
    }

    fn start_system(&mut self) {
        if self.devices.is_none() {
            self.set_system_state(SourceState::Unavailable("áudio do Windows indisponível".into()));
            return;
        }
        self.set_system_state(SourceState::Starting);
        let target = CaptureTarget::SystemAudio {
            allow_process_loopback: self.configuration.process_loopback && self.process_loopback_works,
        };
        let devices = self.devices.as_ref().unwrap();
        let result = capture::start(&target, devices, self.system_pipeline.clone(), self.event_sender());
        match result {
            Ok(handle) => {
                if !handle.info.process_loopback {
                    // Remember, so restarts go straight to the endpoint loopback.
                    self.process_loopback_works = false;
                }
                self.published.lock().unwrap_or_else(std::sync::PoisonError::into_inner).process_loopback = handle.info.process_loopback;
                self.system = Some(handle);
                self.set_system_state(SourceState::Running);
            }
            Err(e) => {
                log::error!("system capture failed: {}", e.message());
                self.set_system_state(SourceState::Unavailable(e.message()));
            }
        }
    }

    fn stop_system(&mut self, state: SourceState) {
        if let Some(h) = self.system.take() {
            h.stop();
            self.system_pipeline.end_run();
        }
        self.set_system_state(state);
    }

    // MARK: Microphone source

    fn reconcile_microphone(&mut self, force: bool) {
        let wanted = self.configuration.enabled && self.configuration.capture_microphone && !self.suspended;
        if !wanted {
            self.stop_microphone(SourceState::Off);
            return;
        }
        if devices::microphone_blocked_by_privacy() {
            self.stop_microphone(SourceState::PermissionDenied);
            return;
        }
        if force || self.microphone.is_none() {
            self.start_microphone();
        }
    }

    fn start_microphone(&mut self) {
        if let Some(h) = self.microphone.take() {
            h.stop();
            self.microphone_pipeline.end_run();
        }
        if self.devices.is_none() {
            self.set_microphone_state(SourceState::Unavailable("áudio do Windows indisponível".into()));
            return;
        }
        self.set_microphone_state(SourceState::Starting);
        let devices = self.devices.as_ref().unwrap();
        // A selected microphone that is not connected falls back to the default one
        // (and comes back automatically when it reappears, see `device_changed`).
        let mut device_id = self.configuration.microphone_id.clone();
        if let Some(id) = &device_id {
            if !devices.is_active(id) {
                device_id = None;
            }
        }
        let target = CaptureTarget::Microphone { device_id };
        let result = capture::start(&target, devices, self.microphone_pipeline.clone(), self.event_sender());
        match result {
            Ok(handle) => {
                self.published.lock().unwrap_or_else(std::sync::PoisonError::into_inner).active_microphone_id = handle.info.device_id.clone();
                self.microphone = Some(handle);
                self.set_microphone_state(SourceState::Running);
            }
            Err(CaptureError::AccessDenied) => {
                log::warning!("microphone access denied by Windows privacy settings");
                self.set_microphone_state(SourceState::PermissionDenied);
            }
            Err(e) => {
                log::error!("microphone capture failed: {}", e.message());
                self.set_microphone_state(SourceState::Unavailable(e.message()));
            }
        }
    }

    fn stop_microphone(&mut self, state: SourceState) {
        if let Some(h) = self.microphone.take() {
            h.stop();
            self.microphone_pipeline.end_run();
        }
        self.published.lock().unwrap_or_else(std::sync::PoisonError::into_inner).active_microphone_id = None;
        self.set_microphone_state(state);
    }

    fn event_sender(&self) -> Sender<CaptureEvent> {
        self.capture_tx.clone().expect("capture event channel")
    }

    // MARK: State

    fn set_system_state(&mut self, state: SourceState) {
        if self.system_state != state {
            self.system_state = state;
            self.notify_state_change();
        }
    }

    fn set_microphone_state(&mut self, state: SourceState) {
        if self.microphone_state != state {
            self.microphone_state = state;
            self.notify_state_change();
        }
    }

    fn notify_state_change(&self) {
        {
            let mut p = self.published.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            p.system = self.system_state.clone();
            p.microphone = self.microphone_state.clone();
        }
        post(self.notify, WM_APP_STATE, 0);
    }
}
