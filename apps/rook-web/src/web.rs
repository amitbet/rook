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
use std::sync::{Arc, Once};

use rook_content::Resolver;
use rook_dom::InstanceId;
use rook_engine::{InputEvent, MouseLock, console};
use rook_render::WindowSurface;
use rook_scene::{Installed, SceneCache};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{HtmlCanvasElement, KeyboardEvent, MouseEvent, WheelEvent};

use crate::input::{Held, fit, wheel_steps};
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

/// Runs as the module is instantiated, and only once however often it's
/// called: wasm-bindgen's glue also exports it to the page (`start()`),
/// and constructors run twice would loop Luau's flag registry.
#[wasm_bindgen(start)]
fn start() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        #[allow(
            unsafe_code,
            reason = "the constructors run once, before any other code"
        )]
        // SAFETY: nothing has run yet that the constructors could disturb,
        // and `ONCE` keeps them from running again.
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
    });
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

/// Times the page makes a new GPU surface after losing one before it
/// gives up, and how long it waits before each.
const RECOVERIES: u32 = 3;
const RECOVERY_WAIT_MS: i32 = 1000;

/// Everything the page runs.
#[derive(Debug)]
struct App {
    canvas: HtmlCanvasElement,
    /// `None` while a lost one is being made again.
    surface: Option<WindowSurface>,
    content: Arc<Resolver>,
    scene: SceneCache,
    play: Play,
    /// Input since the last frame, applied as it starts.
    events: Vec<InputEvent>,
    /// Keys and buttons the game was told are down.
    held: Held,
    /// How the game wants the mouse held, as of the last frame.
    lock: MouseLock,
    /// Whether the canvas has the pointer lock now: the browser takes it
    /// away on Escape, and refuses it outside a user gesture.
    locked: bool,
    /// `None` where the page can't play sound.
    audio: Option<rook_audio::Output<InstanceId>>,
    /// The game heard something as of the last frame.
    heard: bool,
    /// What the page shows over the game: why it stopped drawing, or that
    /// it's starting to again.
    status: Option<String>,
    /// New surfaces made since the last frame that drew.
    recoveries: u32,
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

fn document() -> Option<web_sys::Document> {
    web_sys::window().and_then(|w| w.document())
}

/// The canvas's size in device pixels, as it's shown.
fn shown_size(canvas: &HtmlCanvasElement) -> (u32, u32) {
    let ratio = web_sys::window().map_or(1.0, |w| w.device_pixel_ratio());
    let w = (f64::from(canvas.client_width()) * ratio).round().max(1.0);
    let h = (f64::from(canvas.client_height()) * ratio).round().max(1.0);
    (w as u32, h as u32)
}

/// Canvas pixels per CSS pixel: the device's pixel ratio, less where the
/// canvas is drawn smaller than shown ([`fit`]).
fn canvas_scale(canvas: &HtmlCanvasElement) -> f32 {
    let shown = canvas.client_width();
    if shown <= 0 {
        return 1.0;
    }
    canvas.width() as f32 / shown as f32
}

/// A GPU surface drawing into `canvas` at its shown size, as large as
/// the GPU allows.
async fn make_surface(canvas: &HtmlCanvasElement) -> Result<WindowSurface, String> {
    let (width, height) = shown_size(canvas);
    canvas.set_width(width);
    canvas.set_height(height);
    let target = wgpu::SurfaceTarget::Canvas(canvas.clone());
    let mut surface = WindowSurface::create(target, width, height, true)
        .await
        .map_err(|e| e.to_string())?;
    let (fit_w, fit_h) = fit(width, height, surface.max_size());
    if (fit_w, fit_h) != (width, height) {
        canvas.set_width(fit_w);
        canvas.set_height(fit_h);
        surface.resize(fit_w, fit_h);
    }
    // Per-stage GPU timings read the clock a dozen times a frame, and
    // each read crosses into JavaScript; the page shows frame times only.
    surface.renderer_mut().set_stage_timing(false);
    Ok(surface)
}

#[wasm_bindgen]
impl RookWeb {
    /// Start the sample world in Play mode and draw it into `canvas`
    /// from the next animation frame on. Fails if the browser has no
    /// WebGPU adapter, or the world doesn't start.
    pub async fn start(canvas: HtmlCanvasElement) -> Result<RookWeb, JsValue> {
        crate::platform::install();
        load_fonts().await;
        let mut surface = make_surface(&canvas)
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
        let (width, height) = surface.size();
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
        // The device opens with the first sound, and plays once the
        // player has pressed something (`resume_audio`).
        let audio = rook_audio::Output::new(rook_audio::Device::Default, 1.0);
        play.view_mut()
            .set_output_devices(rook_audio::output_devices());
        let app = Rc::new(RefCell::new(App {
            canvas: canvas.clone(),
            surface: Some(surface),
            content,
            scene,
            play,
            events: Vec::new(),
            held: Held::default(),
            lock: MouseLock::Free,
            locked: false,
            audio: Some(audio),
            heard: false,
            status: None,
            recoveries: 0,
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

    /// What the page should show over the game, if anything: that it
    /// lost the GPU and is starting again, or why it stopped.
    pub fn status(&self) -> Option<String> {
        self.app.borrow().status.clone()
    }

    /// The GPU drawing the page.
    pub fn gpu(&self) -> String {
        let app = self.app.borrow();
        app.surface
            .as_ref()
            .map_or_else(String::new, |s| s.renderer().gpu().to_owned())
    }

    /// Frames of sound played since the device opened, and the loudest
    /// sample of the last buffer (0 to 1): `[frames, peak]`.
    pub fn audio_heard(&self) -> Vec<f64> {
        let app = self.app.borrow();
        let (frames, peak) = app
            .audio
            .as_ref()
            .map_or((0, 0.0), rook_audio::Output::heard);
        vec![frames as f64, f64::from(peak)]
    }

    /// Lose the GPU device, as a GPU reset would (testing recovery).
    pub fn lose_device(&self) {
        if let Some(surface) = &self.app.borrow().surface {
            surface.lose_device();
        }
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
            self.app.borrow_mut().queue(InputEvent::Key {
                code: code.to_owned(),
                down,
            });
        }
    }
}

/// Fetch Rook's own fonts from beside the page (`fonts/`, which build.sh
/// copies there) and hand them to the content resolver, so GUI text
/// draws. Kept out of the module: they're half a megabyte compressed,
/// and the browser caches them on their own. Without them the game
/// still runs, with no text.
async fn load_fonts() {
    use rook_content::resolver::own_files::{FONT_FILES, FONT_FOLDER, add_own_file};
    let Some(window) = web_sys::window() else {
        return;
    };
    // All asked for at once, then taken in turn.
    let requests: Vec<_> = FONT_FILES
        .iter()
        .map(|name| (name, window.fetch_with_str(&format!("fonts/{name}"))))
        .collect();
    let mut missing = Vec::new();
    for (name, request) in requests {
        match fetch_bytes(request).await {
            Ok(bytes) => add_own_file(&format!("{FONT_FOLDER}{name}"), bytes.into()),
            Err(e) => missing.push(format!("{name} ({e})")),
        }
    }
    if !missing.is_empty() {
        tracing::warn!(target: "content", "fonts didn't load, so GUI text won't draw: {}", missing.join(", "));
    }
}

async fn fetch_bytes(request: js_sys::Promise) -> Result<Vec<u8>, String> {
    use wasm_bindgen_futures::JsFuture;
    let describe = |e: JsValue| e.as_string().unwrap_or_else(|| format!("{e:?}"));
    let response: web_sys::Response = JsFuture::from(request)
        .await
        .map_err(describe)?
        .dyn_into()
        .map_err(describe)?;
    if !response.ok() {
        return Err(format!("HTTP {}", response.status()));
    }
    let buffer = JsFuture::from(response.array_buffer().map_err(describe)?)
        .await
        .map_err(describe)?;
    Ok(js_sys::Uint8Array::new(&buffer).to_vec())
}

/// Keep drawing: each animation frame runs [`App::frame`] and asks for
/// the next, until the surface breaks; [`recover`] starts it again.
fn run_frames(app: Rc<RefCell<App>>) {
    type Tick = Closure<dyn FnMut(f64)>;
    let tick: Rc<RefCell<Option<Tick>>> = Rc::new(RefCell::new(None));
    let next = tick.clone();
    *tick.borrow_mut() = Some(Closure::new(move |now: f64| {
        let broken = app.borrow_mut().frame(now);
        match broken {
            None => {
                if let Some(f) = next.borrow().as_ref() {
                    request_frame(f);
                }
            }
            Some(why) => {
                // The closure lets go of itself; the loop starts anew.
                next.borrow_mut().take();
                wasm_bindgen_futures::spawn_local(recover(app.clone(), why));
            }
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

/// Draw again after the surface broke (`why`): a new device and surface,
/// and the scene sent to it afresh, up to [`RECOVERIES`] times before the
/// page says it has stopped. The game itself keeps its state.
async fn recover(app: Rc<RefCell<App>>, why: String) {
    let canvas = {
        let mut a = app.borrow_mut();
        a.surface = None;
        a.recoveries += 1;
        if a.recoveries > RECOVERIES {
            let message = format!("Rook stopped drawing: {why}. Reload the page to start again.");
            web_sys::console::error_1(&message.clone().into());
            a.status = Some(message);
            return;
        }
        let message = format!("Lost the GPU ({why}); starting to draw again…");
        web_sys::console::warn_1(&message.clone().into());
        a.status = Some(message);
        a.canvas.clone()
    };
    sleep_ms(RECOVERY_WAIT_MS).await;
    match make_surface(&canvas).await {
        Ok(mut surface) => {
            {
                let mut guard = app.borrow_mut();
                let a = &mut *guard;
                let (width, height) = surface.size();
                a.play.set_viewport(width, height);
                let camera = a.play.camera();
                // Everything the old device held (meshes, images) goes
                // to the new one: a scene made anew sends it all.
                a.scene =
                    SceneCache::for_data_model(a.play.view_mut(), &a.content, camera.position);
                let renderer = surface.renderer_mut();
                Installed::find(&a.content).apply(renderer);
                a.scene.show_all(renderer);
                a.surface = Some(surface);
                a.status = None;
                a.last = None;
            }
            web_sys::console::info_1(&"Rook: drawing again".into());
            run_frames(app);
        }
        Err(e) => {
            let why = format!("{why}; then couldn't start drawing again: {e}");
            Box::pin(recover(app, why)).await;
        }
    }
}

/// Wait `ms` milliseconds without blocking the page.
async fn sleep_ms(ms: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        if let Some(window) = web_sys::window() {
            let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
        }
    });
    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
}

impl App {
    /// Queue `event` for the next frame, unless it releases what the game
    /// doesn't hold or presses what it does ([`Held`]).
    fn queue(&mut self, event: InputEvent) {
        if self.held.note(&event) {
            self.events.push(event);
        }
    }

    /// Let go of every key and button: the page stopped hearing them
    /// (focus left it, or it was hidden).
    fn release_all(&mut self) {
        let released = self.held.release_all();
        self.events.extend(released);
    }

    /// Let sound play: the browser allows it from a user gesture on.
    fn resume_audio(&mut self) {
        if let Some(audio) = &mut self.audio {
            audio.resume();
        }
    }

    /// One frame at `now` (`performance.now()`, ms). Returns why the
    /// surface can't draw any more, if it can't.
    fn frame(&mut self, now: f64) -> Option<String> {
        if let Some(why) = self.surface.as_ref().and_then(WindowSurface::broken) {
            return Some(why);
        }
        let start = now_ms();
        // `Play::advance` keeps a long gap (a hidden tab) to a few steps.
        let dt = self
            .last
            .map_or(crate::link::STEP, |last| ((now - last) / 1000.0).max(0.0));
        let interval = self.last.map_or(0.0, |last| now - last);
        self.last = Some(now);

        self.follow_size();
        for event in self.events.drain(..) {
            self.play.input(event);
        }
        let dt = dt.min(crate::link::MAX_FRAME);
        self.clock += dt;
        self.play.advance(dt);
        self.print_logs();
        self.follow_mouse_lock();
        self.play_sound();

        let camera = self.play.camera();
        let surface = self.surface.as_mut()?;
        let (width, height) = surface.size();
        self.scene.set_view(&camera, width, height);
        let changes = self.scene.update(self.play.view_mut(), camera.position);
        changes.apply(&self.scene, surface.renderer_mut());
        surface.draw(&camera, self.clock, || {});
        if surface.presented() {
            self.recoveries = 0;
        }

        self.note_stats(now, now_ms() - start, interval);
        None
    }

    /// Tell the audio device what the game hears now.
    fn play_sound(&mut self) {
        let Some(audio) = &mut self.audio else {
            return;
        };
        // In silence the device was told of, there is nothing to gather.
        let view = self.play.view();
        let heard = view.hears_anything();
        if heard || self.heard {
            audio.sync(&view.mix());
        }
        self.heard = heard;
    }

    /// Follow the canvas's shown size (the page resized, or the zoom),
    /// drawn no larger than the GPU allows.
    fn follow_size(&mut self) {
        let Some(surface) = &mut self.surface else {
            return;
        };
        let (shown_w, shown_h) = shown_size(&self.canvas);
        let (width, height) = fit(shown_w, shown_h, surface.max_size());
        if (width, height) != surface.size() {
            self.canvas.set_width(width);
            self.canvas.set_height(height);
            if surface.resize(width, height) {
                self.play.set_viewport(width, height);
            }
        }
    }

    /// Hold the mouse as the game asks: with pointer lock, which the
    /// browser grants only around a user gesture (the right button that
    /// turns the camera is one). Moves while it's wanted reach the game
    /// as movement, locked or not; a lock the browser took away (Escape)
    /// is asked for again with the next press ([`listen`]).
    fn follow_mouse_lock(&mut self) {
        let want = self.play.mouse_lock();
        if want == self.lock {
            return;
        }
        self.lock = want;
        match want {
            MouseLock::Free => {
                if let Some(document) = document()
                    && self.locked
                {
                    document.exit_pointer_lock();
                }
            }
            MouseLock::Center | MouseLock::InPlace => self.request_lock(),
        }
    }

    fn request_lock(&self) {
        if !self.locked {
            self.canvas.request_pointer_lock();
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

/// The DOM's mouse button as Roblox numbers it: the DOM numbers left,
/// middle, right as 0, 1, 2; Roblox's are left 1, right 2, middle 3.
fn roblox_button(e: &MouseEvent) -> Option<u8> {
    match e.button() {
        0 => Some(1),
        2 => Some(2),
        1 => Some(3),
        _ => None,
    }
}

/// Queue the canvas's input for the frame. Keys come while the canvas
/// has focus (it's made focusable), so typing elsewhere on the page
/// isn't the game's. Whatever is held is let go when the page stops
/// hearing about it: the canvas or the window loses focus, or the tab is
/// hidden; a button let go outside the canvas comes from the window.
fn listen(app: &Rc<RefCell<App>>, canvas: &HtmlCanvasElement) -> Result<(), JsValue> {
    let window = web_sys::window().ok_or("no window")?;
    let document = window.document().ok_or("no document")?;
    canvas.set_tab_index(0);
    let _ = canvas.focus();

    for (kind, down) in [("keydown", true), ("keyup", false)] {
        let app = app.clone();
        on(canvas, kind, move |e: KeyboardEvent| {
            let Some(code) = crate::keys::roblox_key(&e.code()) else {
                return;
            };
            // The browser's own shortcuts on these keys (scrolling,
            // focus moves) would fight the game.
            e.prevent_default();
            let mut app = app.borrow_mut();
            if down {
                app.resume_audio();
            }
            app.queue(InputEvent::Key {
                code: code.to_owned(),
                down,
            });
        })?;
    }
    {
        let app = app.clone();
        let target = canvas.clone();
        on(canvas, "mousedown", move |e: MouseEvent| {
            let _ = target.focus();
            let Some(button) = roblox_button(&e) else {
                return;
            };
            e.prevent_default();
            let mut app = app.borrow_mut();
            app.resume_audio();
            // A press is a gesture the browser grants the lock in.
            if app.lock != MouseLock::Free {
                app.request_lock();
            }
            app.queue(InputEvent::MouseButton { button, down: true });
        })?;
    }
    {
        // From the window, so a button let go outside the canvas comes
        // up too; one the canvas didn't see go down is dropped (`Held`).
        let app = app.clone();
        on(&window, "mouseup", move |e: MouseEvent| {
            let Some(button) = roblox_button(&e) else {
                return;
            };
            app.borrow_mut().queue(InputEvent::MouseButton {
                button,
                down: false,
            });
        })?;
    }
    {
        let app = app.clone();
        let target = canvas.clone();
        on(canvas, "mousemove", move |e: MouseEvent| {
            let mut app = app.borrow_mut();
            let scale = canvas_scale(&target);
            let event = if app.lock == MouseLock::Free {
                InputEvent::MouseMove {
                    x: e.offset_x() as f32 * scale,
                    y: e.offset_y() as f32 * scale,
                }
            } else {
                InputEvent::MouseMotion {
                    dx: e.movement_x() as f32 * scale,
                    dy: e.movement_y() as f32 * scale,
                }
            };
            app.events.push(event);
        })?;
    }
    {
        let app = app.clone();
        on(canvas, "wheel", move |e: WheelEvent| {
            e.prevent_default();
            let steps = wheel_steps(e.delta_y(), e.delta_mode());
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
            let mut app = app.borrow_mut();
            if !focused {
                app.release_all();
            }
            app.events.push(InputEvent::Focus { focused });
        })?;
    }
    {
        // Another window or app took focus (the canvas may not hear).
        let app = app.clone();
        on(&window, "blur", move |_: web_sys::FocusEvent| {
            app.borrow_mut().release_all();
        })?;
    }
    {
        let app = app.clone();
        let doc = document.clone();
        on(&document, "visibilitychange", move |_: web_sys::Event| {
            if doc.visibility_state() == web_sys::VisibilityState::Hidden {
                app.borrow_mut().release_all();
            }
        })?;
    }
    {
        // The browser says whether the lock took, or ended (Escape):
        // what `follow_mouse_lock` and the next press go by.
        let app = app.clone();
        let doc = document.clone();
        let target = canvas.clone();
        on(&document, "pointerlockchange", move |_: web_sys::Event| {
            let locked = doc
                .pointer_lock_element()
                .is_some_and(|e| e.is_same_node(Some(target.as_ref())));
            app.borrow_mut().locked = locked;
        })?;
    }
    {
        let app = app.clone();
        on(&document, "pointerlockerror", move |_: web_sys::Event| {
            app.borrow_mut().locked = false;
            tracing::debug!("the browser refused the pointer lock");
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
