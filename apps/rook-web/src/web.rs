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
use std::sync::Once;

use rook_dom::InstanceId;
use rook_engine::{InputEvent, MouseLock, Options, console};
use rook_render::{WindowSurface, fit_texture as fit};
use rook_scene::{Installed, SceneCache};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::{HtmlCanvasElement, KeyboardEvent, MouseEvent, WheelEvent};

use crate::input::{Held, wheel_steps};
use crate::net::{Event, Traffic};
use crate::play::Play;
use crate::socket::{Connection, Polled, Socket};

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
    /// Bytes each way at the start of this second, over a wire link.
    traffic: Option<Traffic>,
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
    options: Options,
    /// The game being played and drawn; `None` before one starts, and
    /// while joining (again).
    game: Option<Game>,
    /// The hosted server, when the game is played on one.
    connection: Option<Connection>,
    /// Joins again since the session was last stable ([`STABLE_MS`]).
    rejoins: u32,
    /// When the session last joined, until it has been up for
    /// [`STABLE_MS`].
    joined_at: Option<f64>,
    /// A close asked to join again: the frame loop (or the background
    /// step) starts it, for the connection of this generation.
    rejoin_wanted: Option<u64>,
    /// Counts connections: every connect, disconnect, rejoin and the
    /// end of the page start a new one, so work still pending for an
    /// older one (a `reopen` that resolves late) sees it's stale.
    generation: u64,
    /// `performance.now()` when the frame loop last ran a frame: the
    /// background step ([`run_background`]) runs when it hasn't lately.
    last_frame: f64,
    /// Chat and presence lines the page hasn't shown yet.
    chat: Vec<String>,
    /// The page's DOM listeners, removed with it.
    listeners: Vec<DomListener>,
    /// [`RookWeb::dispose`] was called: the frame loop stops.
    disposed: bool,
    /// Why nothing can play any more, if it can't: disposed, or the GPU
    /// gone for good. `connect` and `play_local` refuse with it.
    stopped: Option<Stopped>,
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

/// A game: its client (with its server, or the link to one) and the
/// scene drawn from it.
#[derive(Debug)]
struct Game {
    play: Play,
    scene: SceneCache,
}

/// Joins again in a row before the page gives up, and the wait before
/// each.
const REJOINS: u32 = 5;
const REJOIN_WAIT_MS: i32 = 1000;

/// How long a session must stay joined before the rejoin budget starts
/// over: a server that welcomes then drops the client at once would
/// otherwise have it join again forever.
const STABLE_MS: f64 = 10_000.0;

/// How often the session is read while the frame loop doesn't run (a
/// hidden tab, which gets no animation frames; the GPU being made
/// again), and how long without a frame counts as that.
const BACKGROUND_MS: i32 = 1000;
const NO_FRAMES_MS: f64 = 500.0;

/// Why a [`RookWeb`] can't play any more: what `connect` and
/// `play_local` throw, a JavaScript `Error` named [`name`](Self::name).
#[derive(Debug, Clone)]
struct Stopped {
    name: &'static str,
    message: String,
}

impl Stopped {
    /// [`RookWeb::dispose`] was called.
    const DISPOSED: &'static str = "RookDisposed";
    /// Drawing failed for good ([`recover`] ran out).
    const GPU_LOST: &'static str = "RookStopped";

    fn error(&self) -> JsValue {
        named_error(self.name, &self.message)
    }
}

/// The game in a page: made by [`RookWeb::start`], which keeps drawing
/// it into the canvas until the page closes.
#[wasm_bindgen]
#[derive(Debug)]
pub struct RookWeb {
    app: Rc<RefCell<App>>,
}

/// A JavaScript `Error` named `name`, which a wrapper can tell apart
/// (`error.name === "NoWebGPU"`).
fn named_error(name: &str, message: &str) -> JsValue {
    let error = js_sys::Error::new(message);
    error.set_name(name);
    error.into()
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
    let target = wgpu::SurfaceTarget::Canvas(canvas.clone());
    // `create` fits the size to the GPU before it first configures the
    // surface, which sizes the canvas to match.
    let mut surface = WindowSurface::create(target, width, height, true)
        .await
        .map_err(|e| e.to_string())?;
    // Per-stage GPU timings read the clock a dozen times a frame, and
    // each read crosses into JavaScript; the page shows frame times only.
    surface.renderer_mut().set_stage_timing(false);
    Ok(surface)
}

#[wasm_bindgen]
impl RookWeb {
    /// Get ready to draw into `canvas`: the GPU, Rook's fonts, the
    /// page's input and the frame loop. Nothing plays until
    /// [`play_local`](Self::play_local) or [`connect`](Self::connect).
    /// Fails if the browser has no WebGPU adapter.
    pub async fn create(canvas: HtmlCanvasElement) -> Result<RookWeb, JsValue> {
        let has_gpu = web_sys::window()
            .map(|w| js_sys::Reflect::get(&w.navigator(), &"gpu".into()))
            .is_some_and(|gpu| gpu.is_ok_and(|g| !g.is_undefined() && !g.is_null()));
        if !has_gpu {
            return Err(named_error(
                "NoWebGPU",
                "Rook needs WebGPU, which this browser doesn't offer: use a recent Chrome, Edge, Safari or Firefox.",
            ));
        }
        crate::platform::install();
        load_fonts().await;
        let surface = make_surface(&canvas).await.map_err(|e| {
            named_error(
                "NoWebGPU",
                &format!("Couldn't start drawing with WebGPU: {e}"),
            )
        })?;
        let gpu = surface.renderer().gpu().to_owned();
        console::print_message(rook_lua::MessageType::Info, &format!("GPU: {gpu}"));
        // The device opens with the first sound, and plays once the
        // player has pressed something (`resume_audio`).
        let audio = rook_audio::Output::new(rook_audio::Device::Default, 1.0);
        let app = Rc::new(RefCell::new(App {
            canvas: canvas.clone(),
            surface: Some(surface),
            options: crate::options(),
            game: None,
            connection: None,
            rejoins: 0,
            joined_at: None,
            rejoin_wanted: None,
            generation: 0,
            last_frame: now_ms(),
            chat: Vec::new(),
            listeners: Vec::new(),
            disposed: false,
            stopped: None,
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
        let listeners = listen(&app, &canvas)?;
        app.borrow_mut().listeners = listeners;
        run_frames(app.clone());
        run_background(app.clone());
        Ok(RookWeb { app })
    }

    /// Stop: the socket closes, the game and its world go, the page's
    /// listeners are removed, the frame loop ends and the GPU device is
    /// let go. The canvas stays the page's; nothing else works after.
    pub fn dispose(&self) {
        let mut app = self.app.borrow_mut();
        app.leave();
        app.game = None;
        app.audio = None;
        app.listeners.clear();
        app.surface = None;
        app.status = None;
        app.disposed = true;
        app.stopped = Some(Stopped {
            name: Stopped::DISPOSED,
            message: "This Rook was disposed: create another (RookWeb.create) to play.".into(),
        });
        if let Some(document) = document()
            && app.locked
        {
            document.exit_pointer_lock();
        }
    }

    /// [`create`](Self::create), then [`play_local`](Self::play_local).
    pub async fn start(canvas: HtmlCanvasElement) -> Result<RookWeb, JsValue> {
        let rook = Self::create(canvas).await?;
        rook.play_local()?;
        Ok(rook)
    }

    /// Play the sample world in Play mode, its server in the page.
    pub fn play_local(&self) -> Result<(), JsValue> {
        let mut app = self.app.borrow_mut();
        if let Some(stopped) = &app.stopped {
            return Err(stopped.error());
        }
        app.leave();
        let load_start = now_ms();
        let play = crate::play_sample(&app.options).map_err(js_error)?;
        app.begin(play);
        console::print_message(
            rook_lua::MessageType::Info,
            &format!("Loaded the sample world in {:.0} ms", now_ms() - load_start),
        );
        Ok(())
    }

    /// Play on a hosted server through `socket`, an open socket to its
    /// `/play` (the DynApp wrapper's `appShell.servers.websocket`: a
    /// `WebSocket`, or anything with its `send`, `close` and
    /// `addEventListener`), as `name`. `reopen`, if given, is
    /// `() => Promise<socket>` opening another socket to the same server:
    /// the page joins again through it when the server asks (the world
    /// was replaced, or the client fell behind); a `reopen` that rejects
    /// ends the connection. Whatever the page was connected to is left
    /// first ([`disconnect`](Self::disconnect)). The game starts once the
    /// server's world arrives; [`status`](Self::status) says how joining
    /// goes.
    ///
    /// Throws, closing `socket`, when this Rook can't play any more: an
    /// `Error` named `RookDisposed` after [`dispose`](Self::dispose), or
    /// `RookStopped` once drawing failed for good (the GPU lost and not
    /// made again); its message says so, for the page to show. A
    /// `TypeError` if `socket` lacks `send`, `close` or
    /// `addEventListener`. [`play_local`](Self::play_local) throws the
    /// same two.
    pub fn connect(
        &self,
        socket: &JsValue,
        name: String,
        reopen: Option<js_sys::Function>,
    ) -> Result<(), JsValue> {
        let mut app = self.app.borrow_mut();
        if let Some(stopped) = &app.stopped {
            // Nothing would show the game: the socket is closed unused.
            crate::socket::close_socket(socket, None);
            return Err(stopped.error());
        }
        app.leave();
        app.game = None;
        let socket = match Socket::attach(socket.clone()) {
            Ok(socket) => socket,
            Err(e) => {
                crate::socket::close_socket(socket, None);
                return Err(e);
            }
        };
        app.status = Some(format!("Joining as {name}…"));
        app.connection = Some(Connection::new(socket, name, reopen));
        Ok(())
    }

    /// Leave the hosted server, keeping the GPU and the page's game
    /// ready for the next [`connect`](Self::connect): the socket closes,
    /// the world and the status go, and a join again still pending is
    /// called off (a socket its `reopen` opens late is closed unused).
    pub fn disconnect(&self) {
        let mut app = self.app.borrow_mut();
        app.leave();
        app.game = None;
        app.status = None;
    }

    /// Say `text` in chat (to everyone on a hosted server; in the page's
    /// own Play mode only the page shows it).
    pub fn chat(&self, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let mut app = self.app.borrow_mut();
        let joined = app.game.is_some();
        match &app.connection {
            Some(connection) if joined => {
                connection.socket.send_text(&crate::net::chat_message(text));
            }
            Some(_) => {}
            None => app.chat.push(format!("You: {text}")),
        }
    }

    /// Chat and presence lines since the last call, for the page to show.
    pub fn take_chat(&self) -> Vec<String> {
        std::mem::take(&mut self.app.borrow_mut().chat)
    }

    /// Bytes `[down, up]` over the link to a hosted server since joining
    /// (`[0, 0]` in the page's own Play mode).
    pub fn traffic(&self) -> Vec<f64> {
        let app = self.app.borrow();
        let t = app
            .game
            .as_ref()
            .and_then(|g| g.play.traffic())
            .unwrap_or_default();
        vec![t.down as f64, t.up as f64]
    }

    /// Where the local player's character stands, `[x, y, z]` in studs,
    /// or nothing before it spawns (debugging and tests).
    pub fn character_position(&self) -> Option<Vec<f32>> {
        let app = self.app.borrow();
        let game = app.game.as_ref()?;
        game.play
            .character_position()
            .map(|p| p.to_array().to_vec())
    }

    /// Where the player named `name`'s character stands, as this page
    /// sees it (debugging and tests).
    pub fn character_position_of(&self, name: &str) -> Option<Vec<f32>> {
        let app = self.app.borrow();
        let game = app.game.as_ref()?;
        let p = game.play.character_position_of(name)?;
        Some(p.to_array().to_vec())
    }

    /// The positions of the parts in the Workspace model `model`, flat
    /// `[x, y, z, x, y, z, ...]` (debugging and tests).
    pub fn model_part_positions(&self, model: &str) -> Vec<f32> {
        let app = self.app.borrow();
        let Some(game) = app.game.as_ref() else {
            return Vec::new();
        };
        let parts = game.play.model_part_positions(model);
        parts.iter().flat_map(glam::Vec3::to_array).collect()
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
        let app = self.app.borrow();
        let game = app.game.as_ref().ok_or("no game is playing")?;
        game.play.view().run_extra_script(source).map_err(js_error)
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

/// Fetch Rook's own fonts from beside the module (`fonts/`, which
/// build.sh copies there; relative to the module's URL, not the page's,
/// so a wrapper page elsewhere finds them) and hand them to the content resolver, so GUI text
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
        .map(|name| {
            (
                name,
                window.fetch_with_str(&format!("{}fonts/{name}", module_folder())),
            )
        })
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

#[wasm_bindgen]
extern "C" {
    /// The glue module's URL (`import.meta.url`).
    #[wasm_bindgen(thread_local_v2, js_namespace = ["import", "meta"], js_name = url)]
    static MODULE_URL: String;
}

/// The folder the module was loaded from, ending in `/`.
fn module_folder() -> String {
    let url = MODULE_URL.with(String::clone);
    let url = url.split(['?', '#']).next().unwrap_or_default();
    match url.rfind('/') {
        Some(slash) => url[..=slash].to_owned(),
        None => String::new(),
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
        if app.borrow().disposed {
            // The closure lets go of itself, and with it the app.
            next.borrow_mut().take();
            return;
        }
        let broken = app.borrow_mut().frame(now);
        start_rejoin(&app);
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

/// Start joining again, if a close asked to.
fn start_rejoin(app: &Rc<RefCell<App>>) {
    let wanted = app.borrow_mut().rejoin_wanted.take();
    if let Some(generation) = wanted {
        wasm_bindgen_futures::spawn_local(rejoin(app.clone(), generation));
    }
}

/// Keep the session going while the frame loop doesn't run: a hidden tab
/// gets no animation frames, but the server keeps sending, and a session
/// that isn't read would queue it all (until [`Arrivals`] gives up on it)
/// and miss its own replies. A timer steps the game without drawing it,
/// as often as the browser lets a hidden tab's timers run.
///
/// [`Arrivals`]: crate::net::Arrivals
fn run_background(app: Rc<RefCell<App>>) {
    let interval: Rc<RefCell<Option<i32>>> = Rc::default();
    let handle = interval.clone();
    let tick = Closure::<dyn FnMut()>::new(move || {
        let done = {
            let a = app.borrow();
            a.disposed || a.stopped.is_some()
        };
        if done {
            if let (Some(window), Some(id)) = (web_sys::window(), handle.borrow_mut().take()) {
                window.clear_interval_with_handle(id);
            }
            return;
        }
        let now = now_ms();
        let idle = now - app.borrow().last_frame > NO_FRAMES_MS;
        if idle {
            app.borrow_mut().step(now);
            start_rejoin(&app);
        }
    });
    if let Some(window) = web_sys::window()
        && let Ok(id) = window.set_interval_with_callback_and_timeout_and_arguments_0(
            tick.as_ref().unchecked_ref(),
            BACKGROUND_MS,
        )
    {
        *interval.borrow_mut() = Some(id);
        // The interval holds it until the page is disposed or stops.
        tick.forget();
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
        if a.disposed {
            return;
        }
        a.surface = None;
        a.recoveries += 1;
        if a.recoveries > RECOVERIES {
            let message = format!("Rook stopped drawing: {why}. Reload the page to start again.");
            web_sys::console::error_1(&message.clone().into());
            // Nothing will show the game again: leave the server rather
            // than stay in its world unseen, and refuse to join another.
            a.leave();
            a.game = None;
            a.stopped = Some(Stopped {
                name: Stopped::GPU_LOST,
                message: message.clone(),
            });
            a.status = Some(message);
            return;
        }
        let message = format!("Lost the GPU ({why}); starting to draw again…");
        web_sys::console::warn_1(&message.clone().into());
        a.status = Some(message);
        a.canvas.clone()
    };
    sleep_ms(RECOVERY_WAIT_MS).await;
    if app.borrow().disposed {
        return;
    }
    match make_surface(&canvas).await {
        // Disposed meanwhile: the new surface goes unused.
        _ if app.borrow().disposed => {}
        Ok(surface) => {
            {
                let mut guard = app.borrow_mut();
                let a = &mut *guard;
                a.surface = Some(surface);
                // Everything the old device held (meshes, images) goes
                // to the new one: a scene made anew sends it all.
                if let Some(game) = a.game.take() {
                    a.begin(game.play);
                }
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

/// Join the hosted server again through a new socket (the connection's
/// `reopen`), after a close that asked for it, if the connection is
/// still `generation` (nothing connected, disconnected or joined again
/// since): up to [`REJOINS`] times before a session stays joined for
/// [`STABLE_MS`], then the page says it was disconnected. A `reopen`
/// that fails, or opens something that isn't a socket, ends the
/// connection: the wrapper rejects it when the connection was replaced
/// on its side, and trying again wouldn't help either way.
async fn rejoin(app: Rc<RefCell<App>>, generation: u64) {
    let (reopen, name) = {
        let mut a = app.borrow_mut();
        if a.generation != generation {
            return;
        }
        let Some(connection) = a.connection.as_ref() else {
            return;
        };
        let Some(reopen) = connection.reopen.clone() else {
            return;
        };
        let name = connection.name.clone();
        a.rejoins += 1;
        if a.rejoins > REJOINS {
            a.leave();
            a.status = Some("Disconnected: couldn't join again. Reload the page to retry.".into());
            return;
        }
        (reopen, name)
    };
    sleep_ms(REJOIN_WAIT_MS).await;
    if app.borrow().generation != generation {
        return;
    }
    let opened = match reopen.call0(&JsValue::NULL) {
        Ok(promise) => match promise.dyn_into::<js_sys::Promise>() {
            Ok(promise) => wasm_bindgen_futures::JsFuture::from(promise).await,
            Err(socket) => Ok(socket),
        },
        Err(e) => Err(e),
    };
    let mut guard = app.borrow_mut();
    let a = &mut *guard;
    if a.generation != generation {
        // Connected elsewhere (or disconnected) meanwhile: this socket is
        // nobody's.
        if let Ok(socket) = &opened {
            crate::socket::close_socket(socket, None);
        }
        return;
    }
    let attached = opened.and_then(|socket| {
        Socket::attach(socket.clone()).inspect_err(|_| crate::socket::close_socket(&socket, None))
    });
    match attached {
        Ok(socket) => {
            if let Some(connection) = a.connection.take() {
                a.generation += 1;
                a.status = Some(format!("Joining again as {name}…"));
                a.connection = Some(Connection::new(socket, name, connection.reopen));
            }
        }
        Err(e) => {
            let why = e
                .dyn_ref::<js_sys::Error>()
                .map(|e| String::from(e.message()))
                .or_else(|| e.as_string())
                .unwrap_or_else(|| format!("{e:?}"));
            web_sys::console::warn_1(&format!("Rook: couldn't open a socket again: {why}").into());
            a.leave();
            a.status = Some(format!("Disconnected: couldn't join again ({why})."));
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
    /// Start drawing and playing `play`: its scene, sent to the renderer.
    fn begin(&mut self, mut play: Play) {
        let content = self
            .options
            .content
            .clone()
            .expect("the page's options have content");
        if let Some(surface) = &mut self.surface {
            let (width, height) = surface.size();
            play.set_viewport(width, height);
        }
        let camera = play.camera();
        let mut scene = SceneCache::for_data_model(play.view_mut(), &content, camera.position);
        if let Some(surface) = &mut self.surface {
            let renderer = surface.renderer_mut();
            Installed::find(&content).apply(renderer);
            scene.show_all(renderer);
        }
        if self.audio.is_some() {
            play.view_mut()
                .set_output_devices(rook_audio::output_devices());
        }
        self.heard = false;
        self.lock = MouseLock::Free;
        self.game = Some(Game { play, scene });
    }

    /// Move joining a hosted server along, and start the game once its
    /// world arrives.
    fn poll_connection(&mut self) {
        let Some(connection) = &mut self.connection else {
            return;
        };
        match connection.poll() {
            Polled::Nothing => {}
            Polled::Joined(link, joined) => {
                let name = connection.name.clone();
                match crate::play_remote(link, &joined, &self.options) {
                    Ok(play) => {
                        self.begin(play);
                        self.joined_at = Some(now_ms());
                        self.status = None;
                        self.chat.push(format!("Joined as {name}"));
                    }
                    Err(e) => {
                        self.leave();
                        self.status = Some(format!("Couldn't start the game: {e}"));
                    }
                }
            }
            Polled::Failed(event) => self.heard_event(event),
        }
    }

    /// Show what the link heard; a close that asks to join again does.
    fn heard_event(&mut self, event: Event) {
        match event {
            Event::Chat { from, text } => self.chat.push(format!("{from}: {text}")),
            Event::Presence { name, joined } => {
                let verb = if joined { "joined" } else { "left" };
                self.chat.push(format!("{name} {verb}"));
            }
            Event::Error(why) => {
                web_sys::console::warn_1(&format!("Rook server: {why}").into());
                if self.game.is_none() {
                    self.leave();
                    self.status = Some(format!("The server refused: {why}"));
                } else {
                    self.chat.push(format!("[server] {why}"));
                }
            }
            Event::Incompatible(why) => {
                web_sys::console::warn_1(&format!("Rook: {why}").into());
                self.leave();
                self.status = Some(why);
            }
            Event::Closed { code, reason } => {
                self.game = None;
                self.joined_at = None;
                self.release_all();
                self.events.clear();
                let can_rejoin = self.connection.as_ref().is_some_and(|c| c.reopen.is_some());
                if crate::net::rejoins(code) && can_rejoin {
                    self.status = Some(format!("Joining again ({code} {reason})…"));
                    self.rejoin_wanted = Some(self.generation);
                } else {
                    let why = if reason.is_empty() {
                        format!("code {code}")
                    } else {
                        format!("{code} {reason}")
                    };
                    self.leave();
                    self.status = Some(format!("Disconnected ({why})."));
                }
            }
        }
    }

    /// Leave the hosted server, if the page is on one: the socket closes,
    /// the world goes, and anything pending for the connection (a join
    /// again) is now stale. The status stays for the caller to set.
    fn leave(&mut self) {
        if let Some(connection) = self.connection.take() {
            connection.socket.close();
            self.game = None;
        }
        self.generation += 1;
        self.rejoin_wanted = None;
        self.rejoins = 0;
        self.joined_at = None;
        self.release_all();
        self.events.clear();
    }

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
        let interval = self.last.map_or(0.0, |last| now - last);
        self.last_frame = start;
        self.follow_size();
        if !self.step(now) {
            return None;
        }
        self.follow_mouse_lock();
        self.play_sound();

        let game = self.game.as_mut()?;
        let camera = game.play.camera();
        let surface = self.surface.as_mut()?;
        let (width, height) = surface.size();
        game.scene.set_view(&camera, width, height);
        let changes = game.scene.update(game.play.view_mut(), camera.position);
        changes.apply(&game.scene, surface.renderer_mut());
        surface.draw(&camera, self.clock, || {});
        if surface.presented() {
            self.recoveries = 0;
        }
        let traffic = game.play.traffic();

        self.note_stats(now, now_ms() - start, interval, traffic);
        None
    }

    /// Step the game to `now` without drawing it: the connection, input,
    /// the game and what it heard. False while nothing plays.
    fn step(&mut self, now: f64) -> bool {
        // `Play::advance` keeps a long gap (a hidden tab) to a few steps.
        let dt = self
            .last
            .map_or(crate::link::STEP, |last| ((now - last) / 1000.0).max(0.0));
        self.last = Some(now);
        if self.joined_at.is_some_and(|at| now_ms() - at >= STABLE_MS) {
            self.joined_at = None;
            self.rejoins = 0;
        }
        self.poll_connection();
        let Some(game) = &mut self.game else {
            // Nothing plays yet: the canvas keeps what it last showed.
            self.events.clear();
            return false;
        };
        for event in self.events.drain(..) {
            game.play.input(event);
        }
        let dt = dt.min(crate::link::MAX_FRAME);
        self.clock += dt;
        game.play.advance(dt);
        for event in game.play.take_events() {
            self.heard_event(event);
        }
        self.print_logs();
        self.game.is_some()
    }

    /// Tell the audio device what the game hears now.
    fn play_sound(&mut self) {
        let (Some(audio), Some(game)) = (&mut self.audio, &self.game) else {
            return;
        };
        // In silence the device was told of, there is nothing to gather.
        let view = game.play.view();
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
            if surface.resize(width, height)
                && let Some(game) = &mut self.game
            {
                game.play.set_viewport(width, height);
            }
        }
    }

    /// Hold the mouse as the game asks: with pointer lock, which the
    /// browser grants only around a user gesture (the right button that
    /// turns the camera is one). Moves while it's wanted reach the game
    /// as movement, locked or not; a lock the browser took away (Escape)
    /// is asked for again with the next press ([`listen`]).
    fn follow_mouse_lock(&mut self) {
        let want = self
            .game
            .as_ref()
            .map_or(MouseLock::Free, |g| g.play.mouse_lock());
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
        let Some(game) = &mut self.game else {
            return;
        };
        for (side, entry) in game.play.take_logs() {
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

    fn note_stats(&mut self, now: f64, work: f64, interval: f64, traffic: Option<Traffic>) {
        let s = &mut self.stats;
        s.frames += 1;
        s.work += work;
        s.worst = s.worst.max(work);
        s.interval += interval;
        if s.since == 0.0 {
            s.since = now;
            s.traffic = traffic;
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
            if let (Some(then), Some(now_t)) = (s.traffic, traffic) {
                let secs = (now - s.since) / 1000.0;
                let rate = |a: u64, b: u64| (b.saturating_sub(a)) as f64 / secs / 1024.0;
                s.last.push_str(&format!(
                    ", net {:.1} KiB/s down / {:.1} KiB/s up",
                    rate(then.down, now_t.down),
                    rate(then.up, now_t.up)
                ));
            }
            web_sys::console::debug_1(&format!("Rook: {}", s.last).into());
            *s = Stats {
                last: std::mem::take(&mut s.last),
                since: now,
                traffic,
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
fn listen(app: &Rc<RefCell<App>>, canvas: &HtmlCanvasElement) -> Result<Vec<DomListener>, JsValue> {
    let mut listeners = Vec::new();
    let window = web_sys::window().ok_or("no window")?;
    let document = window.document().ok_or("no document")?;
    canvas.set_tab_index(0);
    let _ = canvas.focus();

    for (kind, down) in [("keydown", true), ("keyup", false)] {
        let app = app.clone();
        on(&mut listeners, canvas, kind, move |e: KeyboardEvent| {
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
        on(&mut listeners, canvas, "mousedown", move |e: MouseEvent| {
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
        on(&mut listeners, &window, "mouseup", move |e: MouseEvent| {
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
        on(&mut listeners, canvas, "mousemove", move |e: MouseEvent| {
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
        on(&mut listeners, canvas, "wheel", move |e: WheelEvent| {
            e.prevent_default();
            let steps = wheel_steps(e.delta_y(), e.delta_mode());
            if steps != 0.0 {
                app.borrow_mut()
                    .events
                    .push(InputEvent::Wheel { delta: steps });
            }
        })?;
    }
    on(&mut listeners, canvas, "contextmenu", |e: MouseEvent| {
        e.prevent_default()
    })?;
    for (kind, focused) in [("focus", true), ("blur", false)] {
        let app = app.clone();
        on(
            &mut listeners,
            canvas,
            kind,
            move |_: web_sys::FocusEvent| {
                let mut app = app.borrow_mut();
                if !focused {
                    app.release_all();
                }
                app.events.push(InputEvent::Focus { focused });
            },
        )?;
    }
    {
        // Another window or app took focus (the canvas may not hear).
        let app = app.clone();
        on(
            &mut listeners,
            &window,
            "blur",
            move |_: web_sys::FocusEvent| {
                app.borrow_mut().release_all();
            },
        )?;
    }
    {
        let app = app.clone();
        let doc = document.clone();
        on(
            &mut listeners,
            &document,
            "visibilitychange",
            move |_: web_sys::Event| {
                if doc.visibility_state() == web_sys::VisibilityState::Hidden {
                    app.borrow_mut().release_all();
                }
            },
        )?;
    }
    {
        // The browser says whether the lock took, or ended (Escape):
        // what `follow_mouse_lock` and the next press go by.
        let app = app.clone();
        let doc = document.clone();
        let target = canvas.clone();
        on(
            &mut listeners,
            &document,
            "pointerlockchange",
            move |_: web_sys::Event| {
                let locked = doc
                    .pointer_lock_element()
                    .is_some_and(|e| e.is_same_node(Some(target.as_ref())));
                app.borrow_mut().locked = locked;
            },
        )?;
    }
    {
        let app = app.clone();
        on(
            &mut listeners,
            &document,
            "pointerlockerror",
            move |_: web_sys::Event| {
                app.borrow_mut().locked = false;
                tracing::debug!("the browser refused the pointer lock");
            },
        )?;
    }
    Ok(listeners)
}

/// A DOM listener the page added, removed when dropped
/// ([`RookWeb::dispose`]).
struct DomListener {
    target: web_sys::EventTarget,
    kind: &'static str,
    closure: Closure<dyn FnMut(web_sys::Event)>,
}

impl std::fmt::Debug for DomListener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DomListener")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl Drop for DomListener {
    fn drop(&mut self) {
        let _ = self
            .target
            .remove_event_listener_with_callback(self.kind, self.closure.as_ref().unchecked_ref());
    }
}

/// Call `f` with each `kind` event on `target` until the listener in
/// `listeners` is dropped.
fn on<E: JsCast + 'static>(
    listeners: &mut Vec<DomListener>,
    target: &web_sys::EventTarget,
    kind: &'static str,
    mut f: impl FnMut(E) + 'static,
) -> Result<(), JsValue> {
    let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |e: web_sys::Event| {
        if let Ok(e) = e.dyn_into::<E>() {
            f(e);
        }
    });
    target.add_event_listener_with_callback(kind, closure.as_ref().unchecked_ref())?;
    listeners.push(DomListener {
        target: target.clone(),
        kind,
        closure,
    });
    Ok(())
}
