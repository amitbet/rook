//! The page: a canvas drawn with WebGPU, its input, and a frame loop on
//! `requestAnimationFrame`.
//!
//! One thread, as a page without cross-origin isolation has: each frame
//! applies the input that came since the last, steps the game (the local
//! server at a fixed 60 Hz inside [`crate::link::LocalLink`], the client
//! once by the frame's time, as rook-client's live Play mode does), then
//! updates the scene and draws it, all inline. Natively the server and
//! the renderer have threads of their own; Web Workers with a
//! SharedArrayBuffer could later take the server (it only talks through
//! the [`crate::link::Link`] seam) and the content loader's decoding, and
//! wgpu's WebGPU objects could move to a worker's OffscreenCanvas.
//!
//! DOM events only queue [`InputEvent`]s; the frame applies them in a
//! batch before stepping, as the native window's inbox does, so the game
//! sees input at one point in its frame and the page crosses into Rust
//! once per event and once per frame.

use std::cell::RefCell;
use std::rc::Rc;

use rook_engine::{InputEvent, MouseLock, console};
use rook_render::WindowSurface;
use rook_scene::{Installed, SceneCache};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{HtmlCanvasElement, KeyboardEvent, MouseEvent, WheelEvent};

use crate::play::Play;

#[allow(
    unsafe_code,
    reason = "the linker's own function, declared to call it once"
)]
unsafe extern "C" {
    /// The linker's constructor list: C++ static constructors (Luau's
    /// flag registry). Called once here; referencing it also stops the
    /// linker from wrapping every export in a call to it, which would run
    /// them again on each call and loop Luau's registry.
    fn __wasm_call_ctors();
}

/// Runs once, as the module is instantiated.
#[wasm_bindgen(start)]
fn start() {
    #[allow(
        unsafe_code,
        reason = "the constructors run once, before any other code"
    )]
    // SAFETY: nothing has run yet that the constructors could disturb.
    unsafe {
        __wasm_call_ctors();
    };
    std::panic::set_hook(Box::new(|info| {
        web_sys::console::error_1(&format!("Rook panicked: {info}").into());
    }));
    // Rook's own messages (`console::print_message`) to the browser's
    // console, without terminal colors.
    console::set_output(Some(Box::new(|line| {
        web_sys::console::log_1(&line.into());
    })));
    install_tracing();
}

/// Warnings and errors from Rook's crates (`tracing`) to the console.
fn install_tracing() {
    use tracing_subscriber::layer::SubscriberExt;
    let subscriber = tracing_subscriber::registry().with(ConsoleLayer);
    let _ = tracing::subscriber::set_global_default(subscriber);
}

struct ConsoleLayer;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for ConsoleLayer {
    fn enabled(
        &self,
        metadata: &tracing::Metadata<'_>,
        _: tracing_subscriber::layer::Context<'_, S>,
    ) -> bool {
        *metadata.level() <= tracing::Level::WARN
    }

    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct Message(String);
        impl tracing::field::Visit for Message {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if !self.0.is_empty() {
                    self.0.push(' ');
                }
                if field.name() == "message" {
                    self.0.push_str(&format!("{value:?}"));
                } else {
                    self.0.push_str(&format!("{}={value:?}", field.name()));
                }
            }
        }
        let mut message = Message(String::new());
        event.record(&mut message);
        let meta = event.metadata();
        let line = format!("[{}] {}", meta.target(), message.0);
        if *meta.level() == tracing::Level::ERROR {
            web_sys::console::error_1(&line.into());
        } else {
            web_sys::console::warn_1(&line.into());
        }
    }
}

/// Frame times over the last second.
#[derive(Debug, Default)]
struct Stats {
    frames: u32,
    /// Total and worst CPU time of a frame's work (input, step, scene,
    /// draw), in ms.
    work: f64,
    worst: f64,
    /// Time between frames, in ms.
    interval: f64,
    since: f64,
    /// The last full second's summary.
    last: String,
}

/// Everything the page runs.
#[derive(Debug)]
struct App {
    canvas: HtmlCanvasElement,
    surface: WindowSurface,
    scene: SceneCache,
    play: Play,
    /// Input since the last frame, applied as it starts.
    events: Vec<InputEvent>,
    /// How the page holds the mouse for the game, as of the last frame.
    held: MouseLock,
    /// `performance.now()` at the last frame, in ms.
    last: Option<f64>,
    /// Seconds since the game started, which water and grass move by.
    clock: f64,
    stats: Stats,
}

/// The game in a page: made by [`RookWeb::start`], which keeps drawing
/// it into the canvas until the page closes.
#[wasm_bindgen]
#[derive(Debug)]
pub struct RookWeb {
    app: Rc<RefCell<App>>,
}

fn js_error(e: impl std::fmt::Display) -> JsValue {
    JsValue::from_str(&e.to_string())
}

fn now_ms() -> f64 {
    web_sys::window()
        .and_then(|w| w.performance())
        .map_or(0.0, |p| p.now())
}

/// The canvas's size in device pixels, as it's shown.
fn shown_size(canvas: &HtmlCanvasElement) -> (u32, u32) {
    let ratio = web_sys::window().map_or(1.0, |w| w.device_pixel_ratio());
    let w = (f64::from(canvas.client_width()) * ratio).round().max(1.0);
    let h = (f64::from(canvas.client_height()) * ratio).round().max(1.0);
    (w as u32, h as u32)
}

#[wasm_bindgen]
impl RookWeb {
    /// Start the sample world in Play mode and draw it into `canvas`
    /// from the next animation frame on. Fails if the browser has no
    /// WebGPU adapter, or the world doesn't start.
    pub async fn start(canvas: HtmlCanvasElement) -> Result<RookWeb, JsValue> {
        crate::platform::install();
        let (width, height) = shown_size(&canvas);
        canvas.set_width(width);
        canvas.set_height(height);
        let target = wgpu::SurfaceTarget::Canvas(canvas.clone());
        let mut surface = WindowSurface::create(target, width, height, true)
            .await
            .map_err(|e| js_error(format!("Couldn't start drawing (WebGPU): {e}")))?;
        let gpu = surface.renderer().gpu().to_owned();
        console::print_message(rook_lua::MessageType::Info, &format!("GPU: {gpu}"));

        let options = crate::options();
        let content = options
            .content
            .clone()
            .expect("the page's options have content");
        let load_start = now_ms();
        let mut play = crate::play_sample(&options).map_err(js_error)?;
        play.set_viewport(width, height);
        let camera = play.camera();
        let mut scene = SceneCache::for_data_model(play.view_mut(), &content, camera.position);
        let renderer = surface.renderer_mut();
        Installed::find(&content).apply(renderer);
        scene.show_all(renderer);
        console::print_message(
            rook_lua::MessageType::Info,
            &format!("Loaded the sample world in {:.0} ms", now_ms() - load_start),
        );
        let app = Rc::new(RefCell::new(App {
            canvas: canvas.clone(),
            surface,
            scene,
            play,
            events: Vec::new(),
            held: MouseLock::Free,
            last: None,
            clock: 0.0,
            stats: Stats::default(),
        }));
        listen(&app, &canvas)?;
        run_frames(app.clone());
        Ok(RookWeb { app })
    }

    /// Where the local player's character stands, `[x, y, z]` in studs,
    /// or nothing before it spawns (debugging and tests).
    pub fn character_position(&self) -> Option<Vec<f32>> {
        let app = self.app.borrow();
        app.play.character_position().map(|p| p.to_array().to_vec())
    }

    /// The last second's frame times, for a debug overlay.
    pub fn frame_stats(&self) -> String {
        self.app.borrow().stats.last.clone()
    }

    /// The GPU drawing the page.
    pub fn gpu(&self) -> String {
        self.app.borrow().surface.renderer().gpu().to_owned()
    }

    /// Run `source` as a LocalScript on the client (debugging).
    pub fn run_local_script(&self, source: &str) -> Result<(), JsValue> {
        self.app
            .borrow()
            .play
            .view()
            .run_extra_script(source)
            .map_err(js_error)
    }

    /// Queue a key as the keyboard would (`code` is a
    /// `KeyboardEvent.code`), for scripted input.
    pub fn key(&self, code: &str, down: bool) {
        if let Some(code) = crate::keys::roblox_key(code) {
            self.app.borrow_mut().events.push(InputEvent::Key {
                code: code.to_owned(),
                down,
            });
        }
    }
}

/// Keep drawing: each animation frame runs [`App::frame`] and asks for
/// the next.
fn run_frames(app: Rc<RefCell<App>>) {
    type Tick = Closure<dyn FnMut(f64)>;
    let tick: Rc<RefCell<Option<Tick>>> = Rc::new(RefCell::new(None));
    let next = tick.clone();
    *tick.borrow_mut() = Some(Closure::new(move |now: f64| {
        app.borrow_mut().frame(now);
        if let Some(f) = next.borrow().as_ref() {
            request_frame(f);
        }
    }));
    if let Some(f) = tick.borrow().as_ref() {
        request_frame(f);
    }
}

fn request_frame(f: &Closure<dyn FnMut(f64)>) {
    if let Some(window) = web_sys::window() {
        let _ = window.request_animation_frame(f.as_ref().unchecked_ref());
    }
}

impl App {
    /// One frame at `now` (`performance.now()`, ms).
    fn frame(&mut self, now: f64) {
        let start = now_ms();
        // A frame after a long gap (a hidden tab) steps at most 0.1 s, as
        // the native window does.
        let dt = self.last.map_or(crate::link::STEP, |last| {
            ((now - last) / 1000.0).clamp(0.0, 0.1)
        });
        let interval = self.last.map_or(0.0, |last| now - last);
        self.last = Some(now);

        self.follow_size();
        for event in self.events.drain(..) {
            self.play.input(event);
        }
        self.clock += dt;
        self.play.advance(dt);
        self.print_logs();
        self.follow_mouse_lock();

        let camera = self.play.camera();
        let (width, height) = self.surface.size();
        self.scene.set_view(&camera, width, height);
        let changes = self.scene.update(self.play.view_mut(), camera.position);
        changes.apply(&self.scene, self.surface.renderer_mut());
        self.surface.draw(&camera, self.clock, || {});

        self.note_stats(now, now_ms() - start, interval);
    }

    /// Follow the canvas's shown size (the page resized, or the zoom).
    fn follow_size(&mut self) {
        let (width, height) = shown_size(&self.canvas);
        if (width, height) != self.surface.size() {
            self.canvas.set_width(width);
            self.canvas.set_height(height);
            if self.surface.resize(width, height) {
                self.play.set_viewport(width, height);
            }
        }
    }

    /// Hold the mouse as the game asks: with pointer lock, which the
    /// browser grants only while a button is down or a key is pressed
    /// (the right button that turns the camera is). Moves while it's held
    /// reach the game as movement either way.
    fn follow_mouse_lock(&mut self) {
        let want = self.play.mouse_lock();
        if want == self.held {
            return;
        }
        self.held = want;
        match want {
            MouseLock::Free => {
                if let Some(document) = web_sys::window().and_then(|w| w.document()) {
                    document.exit_pointer_lock();
                }
            }
            MouseLock::Center | MouseLock::InPlace => self.canvas.request_pointer_lock(),
        }
    }

    fn print_logs(&mut self) {
        for (side, entry) in self.play.take_logs() {
            let line = match &entry.source {
                Some(source) => format!("{}  -  {side} - {source}", entry.message),
                None => format!("{}  -  {side}", entry.message),
            };
            let line = JsValue::from_str(&line);
            match crate::link::console_level(entry.kind) {
                "error" => web_sys::console::error_1(&line),
                "warn" => web_sys::console::warn_1(&line),
                "info" => web_sys::console::info_1(&line),
                _ => web_sys::console::log_1(&line),
            }
        }
    }

    fn note_stats(&mut self, now: f64, work: f64, interval: f64) {
        let s = &mut self.stats;
        s.frames += 1;
        s.work += work;
        s.worst = s.worst.max(work);
        s.interval += interval;
        if s.since == 0.0 {
            s.since = now;
        }
        if now - s.since >= 1000.0 {
            let n = f64::from(s.frames);
            s.last = format!(
                "{} fps, frame work {:.2} ms avg / {:.2} ms worst, interval {:.2} ms",
                s.frames,
                s.work / n,
                s.worst,
                s.interval / n
            );
            web_sys::console::debug_1(&format!("Rook: {}", s.last).into());
            *s = Stats {
                last: std::mem::take(&mut s.last),
                since: now,
                ..Stats::default()
            };
        }
    }
}

/// Queue the canvas's input for the frame. Keys come from the window
/// while the canvas has focus (it's made focusable), so typing elsewhere
/// on the page isn't the game's.
fn listen(app: &Rc<RefCell<App>>, canvas: &HtmlCanvasElement) -> Result<(), JsValue> {
    canvas.set_tab_index(0);
    let _ = canvas.focus();
    let ratio = move || web_sys::window().map_or(1.0, |w| w.device_pixel_ratio()) as f32;

    for (kind, down) in [("keydown", true), ("keyup", false)] {
        let app = app.clone();
        on(canvas, kind, move |e: KeyboardEvent| {
            let Some(code) = crate::keys::roblox_key(&e.code()) else {
                return;
            };
            // The browser's own shortcuts on these keys (scrolling,
            // focus moves) would fight the game.
            e.prevent_default();
            if e.repeat() {
                return;
            }
            app.borrow_mut().events.push(InputEvent::Key {
                code: code.to_owned(),
                down,
            });
        })?;
    }
    for (kind, down) in [("mousedown", true), ("mouseup", false)] {
        let app = app.clone();
        let target = canvas.clone();
        on(canvas, kind, move |e: MouseEvent| {
            if down {
                let _ = target.focus();
            }
            // The DOM numbers left, middle, right as 0, 1, 2; Roblox's
            // buttons are left 1, right 2, middle 3.
            let button = match e.button() {
                0 => 1,
                2 => 2,
                1 => 3,
                _ => return,
            };
            e.prevent_default();
            app.borrow_mut()
                .events
                .push(InputEvent::MouseButton { button, down });
        })?;
    }
    {
        let app = app.clone();
        on(canvas, "mousemove", move |e: MouseEvent| {
            let mut app = app.borrow_mut();
            let r = ratio();
            let event = if app.held == MouseLock::Free {
                InputEvent::MouseMove {
                    x: e.offset_x() as f32 * r,
                    y: e.offset_y() as f32 * r,
                }
            } else {
                InputEvent::MouseMotion {
                    dx: e.movement_x() as f32 * r,
                    dy: e.movement_y() as f32 * r,
                }
            };
            app.events.push(event);
        })?;
    }
    {
        let app = app.clone();
        on(canvas, "wheel", move |e: WheelEvent| {
            e.prevent_default();
            // One step per notch: browsers report about 100 pixels.
            let steps = (-e.delta_y() / 100.0).clamp(-3.0, 3.0) as f32;
            if steps != 0.0 {
                app.borrow_mut()
                    .events
                    .push(InputEvent::Wheel { delta: steps });
            }
        })?;
    }
    on(canvas, "contextmenu", |e: MouseEvent| e.prevent_default())?;
    for (kind, focused) in [("focus", true), ("blur", false)] {
        let app = app.clone();
        on(canvas, kind, move |_: web_sys::FocusEvent| {
            app.borrow_mut().events.push(InputEvent::Focus { focused });
        })?;
    }
    Ok(())
}

/// Call `f` with each `kind` event on `target`, for the page's life.
fn on<E: JsCast + 'static>(
    target: &web_sys::EventTarget,
    kind: &str,
    mut f: impl FnMut(E) + 'static,
) -> Result<(), JsValue> {
    let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |e: web_sys::Event| {
        if let Ok(e) = e.dyn_into::<E>() {
            f(e);
        }
    });
    target.add_event_listener_with_callback(kind, closure.as_ref().unchecked_ref())?;
    // The page keeps listening until it closes.
    closure.forget();
    Ok(())
}
