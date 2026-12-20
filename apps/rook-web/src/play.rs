//! The page's player: one client, its server behind a [`Link`], stepped
//! once per drawn frame as rook-client's live Play mode steps its client
//! (Roblox runs a client frame per drawn frame). Nothing here touches the
//! browser, so it runs natively in tests.

use glam::Vec3;
use rook_engine::session::host::{ClientHost, Joined, ToClient};
use rook_engine::{DataModel, InputEvent, MouseLock, Options};
use rook_lua::LogEntry;
use rook_render::Camera;

use crate::link::{Link, MAX_FRAME};

/// The page's game: the client's end of a play session.
pub struct Play {
    link: Box<dyn Link>,
    client: ClientHost,
    /// What the link delivered this frame, kept so frames don't allocate.
    inbox: Vec<ToClient>,
    /// Where the camera is when no script drives it (before a character
    /// spawns, or a place without camera code).
    resting: Camera,
}

impl std::fmt::Debug for Play {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Play")
            .field("client", &self.client)
            .finish_non_exhaustive()
    }
}

impl Play {
    /// The client for a player who joined through `link`, with its
    /// LocalScripts started, then `client_scripts` run as LocalScripts.
    pub fn new(
        link: Box<dyn Link>,
        joined: &Joined,
        options: &Options,
        client_scripts: &[&str],
    ) -> Result<Self, String> {
        let client = ClientHost::new(joined, options, &[]).map_err(|e| e.to_string())?;
        for source in client_scripts {
            client.client().run_extra_script(source)?;
        }
        Ok(Self {
            link,
            client,
            inbox: Vec::new(),
            resting: rook_scene::initial_camera(None),
        })
    }

    /// The client's DataModel.
    pub fn view(&self) -> &DataModel {
        self.client.client()
    }

    pub fn view_mut(&mut self) -> &mut DataModel {
        self.client.client_mut()
    }

    /// The server's DataModel, when it runs in the page (debug only).
    pub fn local_server(&self) -> Option<&DataModel> {
        self.link.local_server()
    }

    /// Input from the page, which may send messages at once (clicks).
    pub fn input(&mut self, event: InputEvent) {
        for msg in self.client.input(event) {
            self.link.send(msg);
        }
    }

    pub fn set_viewport(&mut self, width: u32, height: u32) {
        self.view_mut().set_viewport(width, height);
    }

    /// One drawn frame, `dt` seconds after the last (at most
    /// [`MAX_FRAME`] counts: a longer gap is dropped): the link brings
    /// what the server sent (the local one steps it at 60 Hz by the same
    /// time meanwhile), the client applies it and steps once by that time,
    /// and what it sends goes back over the link.
    pub fn advance(&mut self, dt: f64) {
        let dt = dt.clamp(0.0, MAX_FRAME);
        self.link.pump(dt, &mut self.inbox);
        for msg in self.inbox.drain(..) {
            self.client.deliver(&msg);
        }
        self.client.step_by(dt);
        for msg in self.client.outgoing() {
            self.link.send(msg);
        }
        self.link.flush();
    }

    /// What the link heard besides the game since the last call.
    pub fn take_events(&mut self) -> Vec<crate::net::Event> {
        self.link.take_events()
    }

    /// Bytes each way over the link's wire, if it has one.
    pub fn traffic(&self) -> Option<crate::net::Traffic> {
        self.link.traffic()
    }

    /// The camera to draw: the game's when a script drives it, else where
    /// it rests.
    pub fn camera(&self) -> Camera {
        match self.view().scripted_camera() {
            Some(view) => Camera {
                position: view.cframe.position,
                rotation: view.cframe.rotation,
                fov_y: view.fov,
                focus: Some(view.focus),
            },
            None => self.resting,
        }
    }

    /// How the page should hold the mouse (`UserInputService.MouseBehavior`).
    pub fn mouse_lock(&self) -> MouseLock {
        self.view().mouse_lock()
    }

    /// Where the local player's character stands on the client, if it has
    /// one: its HumanoidRootPart's position.
    pub fn character_position(&self) -> Option<Vec3> {
        let w = self.view().runtime().world();
        let dom = &w.dom;
        let player = dom.local_player()?;
        let character = dom.ref_property(player, "Character")?;
        let root = dom.find_first_child(character, "HumanoidRootPart", false)?;
        dom.cframe_property(root, "CFrame").map(|cf| cf.position)
    }

    /// Where the player named `name`'s character stands on this client,
    /// if it can see one (debugging and tests: other players' too).
    pub fn character_position_of(&self, name: &str) -> Option<Vec3> {
        let w = self.view().runtime().world();
        let dom = &w.dom;
        let players = dom.find_service("Players")?;
        let player = dom.find_first_child(players, name, false)?;
        let character = dom.ref_property(player, "Character")?;
        let root = dom.find_first_child(character, "HumanoidRootPart", false)?;
        dom.cframe_property(root, "CFrame").map(|cf| cf.position)
    }

    /// The positions of the parts in the Workspace model `model`, as this
    /// client sees them (debugging and tests).
    pub fn model_part_positions(&self, model: &str) -> Vec<Vec3> {
        let w = self.view().runtime().world();
        let dom = &w.dom;
        let Some(model) = dom
            .find_service("Workspace")
            .and_then(|ws| dom.find_first_child(ws, model, false))
        else {
            return Vec::new();
        };
        dom.children(model)
            .iter()
            .filter_map(|&p| dom.cframe_property(p, "CFrame"))
            .map(|cf| cf.position)
            .collect()
    }

    /// Script output since the last call: the server's (where it runs in
    /// the page), then the client's, each with the side it came from.
    pub fn take_logs(&mut self) -> Vec<(&'static str, LogEntry)> {
        let server = self.link.take_log().into_iter().map(|e| ("Server", e));
        let client = self.view().take_log().into_iter().map(|e| ("Client", e));
        server.chain(client).collect()
    }
}
