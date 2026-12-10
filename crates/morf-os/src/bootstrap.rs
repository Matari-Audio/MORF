#![forbid(unsafe_code)]
//! Native OS event-loop and surface lifecycle driver with 0 Hz idle blocking.

use crate::{DesktopProtocol, IdleScheduler, OsWindowDriver, ScaleFactor, WakeFlag};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EventLoopConfig {
    pub protocol: DesktopProtocol,
    pub initial_width: u32,
    pub initial_height: u32,
    pub initial_scale: ScaleFactor,
    pub vsync_hz: u32,
    pub zero_hz_idle: bool,
}

impl EventLoopConfig {
    pub const fn new(protocol: DesktopProtocol, initial_width: u32, initial_height: u32, initial_scale: ScaleFactor) -> Self {
        Self { protocol, initial_width, initial_height, initial_scale, vsync_hz: 60, zero_hz_idle: true }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum OsEvent {
    PointerMove { x: f32, y: f32 },
    PointerDown { button: u8, x: f32, y: f32 },
    PointerUp { button: u8, x: f32, y: f32 },
    Wheel { dx: f32, dy: f32 },
    KeyDown { keycode: u32, modifiers: u8 },
    TextInput(String),
    Resize { width: u32, height: u32, scale: ScaleFactor },
    FocusChanged(bool),
    AudioWake,
    VSyncTick,
    CloseRequested,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopAction { WaitForever0Hz, PollImmediate, WaitUntilVSync, Exit }

#[derive(Debug)]
pub struct NativeEventLoopDriver {
    config: EventLoopConfig,
    window: OsWindowDriver,
    scheduler: IdleScheduler,
    wake_flag: WakeFlag,
    width: u32,
    height: u32,
    scale: ScaleFactor,
    focused: bool,
    settled: bool,
    needs_render: bool,
    audio_wake_pending: bool,
    running: bool,
    frame_count: u64,
    event_count: u64,
    resize_generation: u64,
}

impl NativeEventLoopDriver {
    pub fn new(config: EventLoopConfig, window: OsWindowDriver, scheduler: IdleScheduler, wake_flag: WakeFlag) -> Self {
        Self {
            width: config.initial_width.max(1),
            height: config.initial_height.max(1),
            scale: config.initial_scale,
            config,
            window,
            scheduler,
            wake_flag,
            focused: true,
            settled: true,
            needs_render: false,
            audio_wake_pending: false,
            running: true,
            frame_count: 0,
            event_count: 0,
            resize_generation: 0,
        }
    }

    pub fn push_event(&mut self, event: OsEvent) -> LoopAction {
        if !self.running { return LoopAction::Exit; }
        self.event_count += 1;
        match event {
            OsEvent::CloseRequested => { self.running = false; self.needs_render = false; self.audio_wake_pending = false; }
            OsEvent::AudioWake => {
                self.wake_flag.signal();
                self.settled = false; self.needs_render = true; self.audio_wake_pending = true;
            }
            OsEvent::Resize { width, height, scale } => {
                self.width = width.max(1); self.height = height.max(1); self.scale = scale;
                self.resize_generation += 1; self.settled = false; self.needs_render = true;
                self.scheduler.push_input_event();
            }
            OsEvent::FocusChanged(focused) => {
                self.focused = focused; self.settled = false; self.needs_render = true;
                self.scheduler.push_input_event();
            }
            OsEvent::PointerMove { .. } | OsEvent::PointerDown { .. } | OsEvent::PointerUp { .. }
            | OsEvent::Wheel { .. } | OsEvent::KeyDown { .. } | OsEvent::TextInput(_) => {
                self.settled = false; self.needs_render = true;
                self.scheduler.push_input_event();
            }
            OsEvent::VSyncTick => { if self.needs_render { self.audio_wake_pending = false; } }
        }
        self.next_action()
    }

    pub fn mark_frame_presented(&mut self, still_animating: bool) -> LoopAction {
        if !self.running { return LoopAction::Exit; }
        self.frame_count += 1;
        self.audio_wake_pending = false;
        self.needs_render = still_animating;
        self.settled = !still_animating;
        self.next_action()
    }

    pub fn next_action(&self) -> LoopAction {
        if !self.running { return LoopAction::Exit; }
        if self.audio_wake_pending { return LoopAction::PollImmediate; }
        if self.needs_render { return LoopAction::WaitUntilVSync; }
        if self.settled && self.config.zero_hz_idle { return LoopAction::WaitForever0Hz; }
        LoopAction::WaitUntilVSync
    }

    pub fn shutdown(&mut self) -> LoopAction { self.push_event(OsEvent::CloseRequested) }
    pub const fn protocol(&self) -> DesktopProtocol { self.config.protocol }
    pub const fn size(&self) -> (u32, u32) { (self.width, self.height) }
    pub const fn scale(&self) -> ScaleFactor { self.scale }
    pub const fn focused(&self) -> bool { self.focused }
    pub const fn frame_count(&self) -> u64 { self.frame_count }
    pub const fn event_count(&self) -> u64 { self.event_count }
    pub const fn resize_generation(&self) -> u64 { self.resize_generation }
    pub fn window_mut(&mut self) -> &mut OsWindowDriver { &mut self.window }
    pub fn scheduler_mut(&mut self) -> &mut IdleScheduler { &mut self.scheduler }
}
