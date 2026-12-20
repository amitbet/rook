//! The server end: the server DataModel, a link per joined client, and
//! what each client is sent and delivers.

use super::*;

#[derive(Debug)]
pub(super) struct Link {
    pub(super) source: Source,
    pub(super) player: InstanceId,
    /// What the client was last told it owns.
    pub(super) owned: rook_lua::OwnedHere,
    /// Its invokes the server's scripts haven't answered yet.
    pub(super) waiting: usize,
    /// Answers to its invokes refused on arrival, waiting to go.
    pub(super) refused: usize,
}

/// What the server's scripts sent before a player joined, for the players
/// there were then. Routed when it goes, so who may see what is decided
/// then, not when it was held.
#[derive(Debug, Default)]
pub(super) struct Held {
    pub(super) audience: Vec<InstanceId>,
    pub(super) remotes: Vec<RemoteMessage>,
    pub(super) effects: Vec<(InstanceId, EffectCall)>,
    pub(super) activations: Vec<ToolActivation>,
}

/// The server end: its DataModel and what each client should see.
#[derive(Debug)]
pub struct ServerHost {
    pub(super) server: DataModel,
    pub(super) clients: Vec<Link>,
    /// Invokes from clients delivered here, by our number: the client and
    /// its own number for the call.
    pub(super) calls: FxHashMap<u64, (usize, u64)>,
    pub(super) next_call: u64,
    /// Invokes the server's scripts sent to a client, by the server's
    /// number: the client index, the only one whose reply resumes it (a
    /// client in another process could otherwise answer another's).
    pub(super) invoked: FxHashMap<u64, usize>,
    /// Answers to invokes refused on arrival, sent after the next
    /// [`ServerHost::outgoing`]'s own.
    pub(super) refusals: Vec<(usize, ToClient)>,
    /// What scripts sent before each join, for those there then.
    pub(super) held: Vec<Held>,
    /// Whether a player has joined yet: until one has, what the place did
    /// as it started (an effect its scripts played) waits for the first.
    pub(super) joined_once: bool,
    /// Players whose first character spawns at the start of a step, once
    /// their look has arrived.
    pub(super) spawning: Vec<InstanceId>,
    /// Humanoids that died, and when their players respawn (`None`
    /// without `CharacterAutoLoads`).
    pub(super) dead: FxHashMap<InstanceId, (InstanceId, Option<f64>)>,
}

impl ServerHost {
    /// Host a server (its scripts already started).
    pub fn new(mut server: DataModel) -> Self {
        // Each client's source reads the frame's changes before they go.
        server.set_auto_trim(false);
        Self {
            server,
            clients: Vec::new(),
            calls: FxHashMap::default(),
            next_call: 0,
            invoked: FxHashMap::default(),
            refusals: Vec::new(),
            held: Vec::new(),
            joined_once: false,
            spawning: Vec::new(),
            dead: FxHashMap::default(),
        }
    }

    pub fn server(&self) -> &DataModel {
        &self.server
    }

    pub fn server_mut(&mut self) -> &mut DataModel {
        &mut self.server
    }

    pub fn player(&self, client: usize) -> Option<InstanceId> {
        self.clients.get(client).map(|c| c.player)
    }

    /// Whether client `client` may be given loose parts near its character
    /// to simulate (automatic network ownership), as a Rook client is;
    /// one that simulates only its character (or nothing) says no.
    pub fn set_takes_parts(&mut self, client: usize, takes: bool) {
        let Some(link) = self.clients.get(client) else {
            return;
        };
        let mut w = self.server.runtime().world_mut();
        if takes {
            w.no_auto_ownership.remove(&link.player);
        } else {
            w.no_auto_ownership.insert(link.player);
        }
    }

    /// Whether client `client` can see server instance `id` (it and its
    /// ancestors replicate to it): what it may name in what it sends.
    pub fn sees(&self, client: usize, id: InstanceId) -> bool {
        let Some(link) = self.clients.get(client) else {
            return false;
        };
        link.source.sees(&self.server.runtime().world().dom, id)
    }

    /// Send client `client` the pose of `part`'s assembly as the server has
    /// it with its next updates, though it sent that pose itself: a host
    /// that refused the client's newer poses of the assembly puts it back
    /// where the server keeps it.
    pub fn resend_pose(&mut self, client: usize, part: InstanceId) {
        let root = {
            let w = self.server.runtime().world();
            w.physics.root_of(part).unwrap_or(part)
        };
        if let Some(link) = self.clients.get_mut(client) {
            link.source.resend_pose(root);
        }
    }

    /// A player joins: the server gets a Player (with an empty Backpack and
    /// PlayerGui) and fires PlayerAdded. Returns the client's index and
    /// what it starts with. With `Players.CharacterAutoLoads` the
    /// character spawns at the start of the next step, once the client
    /// runs, so it arrives like any later change.
    pub fn join(&mut self, name: &str, user_id: i64) -> Result<(usize, Joined), EngineError> {
        // What scripts sent before this player joined goes to those who
        // were there (perhaps nobody): a FireAllClients a moment ago isn't
        // the new one's. Only the first player takes the effects the place
        // played as it started, which a renderer would have shown.
        let effects = if self.joined_once {
            self.take_effects()
        } else {
            Vec::new()
        };
        let held = Held {
            audience: self.clients.iter().map(|c| c.player).collect(),
            remotes: self.server.runtime().take_outbox(),
            effects,
            activations: self.server.runtime().take_tool_activations(),
        };
        self.held.push(held);
        self.joined_once = true;
        let (player, start) = {
            let mut w = self.server.runtime().world_mut();
            let dom = &mut w.dom;
            let start = dom.journal().end();
            let players = dom.get_service("Players")?;
            let player = dom.create_by_name("Player")?;
            dom.set_name(player, name.to_owned())?;
            dom.set_property_by_name(player, "UserId", Value::Int64(user_id))?;
            dom.set_property_by_name(player, "DisplayName", Value::String(name.to_owned()))?;
            for container in ["Backpack", "PlayerGui"] {
                let c = dom.create_by_name(container)?;
                dom.set_parent(c, Some(player))?;
            }
            // Observed: a Player takes these from StarterPlayer once, as it
            // joins; later changes to StarterPlayer don't reach it.
            if let Some(starter) = dom.find_service("StarterPlayer") {
                for (from, to) in STARTER_PLAYER_COPIES {
                    #[expect(
                        clippy::disallowed_methods,
                        reason = "copied as they are, whatever their types"
                    )]
                    let copied = dom
                        .property_by_name(starter, from)
                        .map(|v| dom.set_property_by_name(player, to, v));
                    if let Some(Err(e)) = copied {
                        tracing::warn!("Player.{to} not copied from StarterPlayer: {e}");
                    }
                }
            }
            dom.set_parent(player, Some(players))?;
            w.client_players.insert(player);
            (player, start)
        };
        let players = self.server.runtime().world().dom.find_service("Players");
        self.server.runtime().dispatch_since(start);
        self.server.runtime().welcome_player(player);
        if let Some(players) = players {
            let ud = self.server.runtime().push_instance(player);
            if let Ok(ud) = ud {
                self.server.runtime().fire_event(players, "PlayerAdded", ud);
            }
            self.server.runtime().drain_deferred();
        }
        let auto_loads = players.is_none_or(|p| {
            self.server
                .runtime()
                .world()
                .dom
                .bool_property(p, "CharacterAutoLoads")
                != Some(false)
        });
        if auto_loads {
            self.spawning.push(player);
        }
        let mut source = Source::new(Some(player));
        let (snapshot, signal_behavior) = {
            let w = self.server.runtime().world();
            (source.snapshot(&w.dom), w.signal_behavior)
        };
        self.clients.push(Link {
            source,
            player,
            owned: rook_lua::OwnedHere::default(),
            waiting: 0,
            refused: 0,
        });
        Ok((
            self.clients.len() - 1,
            Joined {
                snapshot,
                player,
                signal_behavior,
            },
        ))
    }

    /// Client `index` left: `Players.PlayerRemoving` fires with its Player,
    /// then its character and Player are destroyed. Later clients move down
    /// one index, as their invokes in flight do.
    pub fn leave(&mut self, index: usize) {
        if index >= self.clients.len() {
            return;
        }
        let link = self.clients.remove(index);
        let player = link.player;
        // Its invokes the scripts haven't answered stop waiting for their
        // callbacks: nobody is there to answer.
        for (ours, _) in self.calls.iter().filter(|(_, (i, _))| *i == index) {
            self.server.runtime().cancel_invoke(*ours);
        }
        self.calls.retain(|_, (i, _)| *i != index);
        for (i, _) in self.calls.values_mut() {
            if *i > index {
                *i -= 1;
            }
        }
        // Its invokes in flight fail, as a script's InvokeClient does when
        // the player leaves before answering.
        let mut unanswered: Vec<u64> = (self.invoked.iter())
            .filter(|&(_, &i)| i == index)
            .map(|(&call, _)| call)
            .collect();
        unanswered.sort_unstable();
        self.invoked.retain(|_, i| *i != index);
        for i in self.invoked.values_mut() {
            if *i > index {
                *i -= 1;
            }
        }
        self.refusals.retain(|(i, _)| *i != index);
        for (i, _) in &mut self.refusals {
            if *i > index {
                *i -= 1;
            }
        }
        for call in unanswered {
            self.fail_invoke(call, "Player has left the game");
        }
        self.spawning.retain(|&p| p != player);
        self.dead.retain(|_, (p, _)| *p != player);
        let players = self.server.runtime().world().dom.find_service("Players");
        if let Some(players) = players
            && let Ok(ud) = self.server.runtime().push_instance(player)
        {
            self.server
                .runtime()
                .fire_event(players, "PlayerRemoving", ud);
            self.server.runtime().drain_deferred();
        }
        // Destroyed as a script's `Destroy()` would, with its signals.
        let character = {
            let w = self.server.runtime().world();
            w.dom.ref_property(player, "Character")
        };
        if let Some(character) = character {
            self.server.runtime().destroy(character);
        }
        self.server.runtime().destroy(player);
        self.server
            .runtime()
            .world_mut()
            .client_players
            .remove(&player);
    }

    /// One frame of the server: players whose looks arrived and dead ones
    /// whose `Players.RespawnTime` passed spawn first, and characters that
    /// died during it are noticed after.
    pub fn step(&mut self) {
        let now = self.server.now();
        let mut due = Vec::new();
        let pending = self.server.runtime().world().avatars_pending.clone();
        self.spawning.retain(|&p| {
            let waiting = pending.contains(&p);
            if !waiting {
                due.push(p);
            }
            waiting
        });
        self.dead.retain(|_, (p, at)| {
            let respawn = at.is_some_and(|at| at <= now + 1e-9);
            if respawn {
                due.push(*p);
            }
            !respawn
        });
        for player in due {
            let gone = self.server.runtime().world().dom.parent(player).is_none();
            if gone {
                continue;
            }
            if let Err(e) = self.server.runtime().load_character(player) {
                let mut w = self.server.runtime().world_mut();
                w.push_log(rook_lua::MessageType::Error, format!("LoadCharacter: {e}"));
            }
        }
        self.server.step();
        self.notice_deaths();
    }

    /// Fire `Died` for players' Humanoids whose health reached 0, and set
    /// their respawn (creator-docs Players.RespawnTime; measured in Studio
    /// 0.744: the new character came 5.3 s after Died with the default 5).
    /// Approximation: the body stays whole until health and death (M9
    /// step 4) break its joints.
    pub(super) fn notice_deaths(&mut self) {
        let now = self.server.now();
        let died: Vec<(InstanceId, InstanceId, Option<f64>)> = {
            let w = self.server.runtime().world();
            let dom = &w.dom;
            let players = dom.find_service("Players");
            let respawn_time = players
                .and_then(|p| dom.number_property(p, "RespawnTime"))
                .unwrap_or(5.0);
            let auto_loads =
                players.is_none_or(|p| dom.bool_property(p, "CharacterAutoLoads") != Some(false));
            self.clients
                .iter()
                .filter_map(|c| {
                    let character = dom.ref_property(c.player, "Character")?;
                    let humanoid = dom.find_first_child_of_class(character, "Humanoid")?;
                    let health = dom.number_property(humanoid, "Health_XML")?;
                    (health <= 0.0 && !self.dead.contains_key(&humanoid))
                        .then(|| (humanoid, c.player, auto_loads.then_some(now + respawn_time)))
                })
                .collect()
        };
        for (humanoid, player, respawn) in died {
            self.dead.insert(humanoid, (player, respawn));
            self.server.runtime().fire_event(humanoid, "Died", ());
            self.server.runtime().drain_deferred();
        }
    }

    /// The replicated changes since the last call, for each client in turn.
    /// Afterwards the server's journal is trimmed.
    pub fn updates(&mut self) -> Vec<ToClient> {
        let updates = {
            let w = self.server.runtime().world();
            let time = w.scheduler.now();
            self.clients
                .iter_mut()
                .map(|c| ToClient::Updates {
                    time,
                    updates: c.source.updates(&w.dom),
                })
                .collect()
        };
        self.server.trim_journal();
        updates
    }

    /// Remote calls the server's scripts made since the last call, by the
    /// client each goes to. An invoke to a player with no client fails at
    /// once.
    pub fn outgoing(&mut self) -> Vec<(usize, ToClient)> {
        self.note_answered();
        let mut out = Vec::new();
        // Each client hears what it owns when that changes.
        for (i, link) in self.clients.iter_mut().enumerate() {
            let owned = rook_lua::owned_by(&mut self.server.runtime().world_mut(), link.player);
            if owned != link.owned {
                link.owned = owned.clone();
                out.push((i, ToClient::Owned(owned)));
            }
        }
        for held in std::mem::take(&mut self.held) {
            self.route(held, false, &mut out);
        }
        // Effect calls go to the clients' renderers: those each step moved
        // into the server's render changes, then any made since. Without
        // clients (Run mode) the server's own renderer takes them.
        let effects = if !self.clients.is_empty() {
            self.take_effects()
        } else {
            if !self.server.drawn() {
                // No client and no renderer of its own: nobody draws them.
                self.server.runtime().world_mut().effect_calls.clear();
            }
            Vec::new()
        };
        let now = Held {
            audience: Vec::new(),
            remotes: self.server.runtime().take_outbox(),
            effects,
            activations: self.server.runtime().take_tool_activations(),
        };
        self.route(now, true, &mut out);
        // Refusals after the answers the scripts gave first.
        for (i, _) in &self.refusals {
            self.clients[*i].refused = 0;
        }
        out.append(&mut self.refusals);
        out
    }

    /// Effect calls made since they were last taken.
    fn take_effects(&mut self) -> Vec<(InstanceId, EffectCall)> {
        let mut calls = std::mem::take(&mut self.server.render_changes.effect_calls);
        calls.append(&mut self.server.runtime().world_mut().effect_calls);
        calls
    }

    /// Address what the scripts sent to the clients in its audience (or
    /// `everyone`) that may see it, as things are now.
    fn route(&mut self, held: Held, everyone: bool, out: &mut Vec<(usize, ToClient)>) {
        let audience = held.audience;
        let hears = |c: &Link| everyone || audience.contains(&c.player);
        if !held.effects.is_empty() {
            // Each client hears of those on instances it can see.
            let w = self.server.runtime().world();
            for (i, link) in self.clients.iter().enumerate().filter(|(_, c)| hears(c)) {
                let seen: Vec<_> = (held.effects.iter())
                    .filter(|(id, _)| link.source.visible(&w.dom, *id))
                    .copied()
                    .collect();
                if !seen.is_empty() {
                    out.push((i, ToClient::Effects(seen)));
                }
            }
        }
        // A server script's activation reaches the client whose character
        // holds the Tool.
        for activation in held.activations {
            let w = self.server.runtime().world();
            let holder = w.dom.parent(activation.tool);
            let client = self.clients.iter().position(|c| {
                hears(c)
                    && holder.is_some()
                    && w.dom.ref_property(c.player, "Character") == holder
                    && c.source.visible(&w.dom, activation.tool)
            });
            if let Some(i) = client {
                out.push((i, ToClient::ActivateTool(activation)));
            }
        }
        let mut sends: Vec<(usize, RemoteKind)> = Vec::new();
        for msg in held.remotes {
            let RemoteMessage { remote, kind, args } = msg;
            match kind {
                RemoteKind::FireClient { player } => {
                    for (i, _) in (self.clients.iter().enumerate())
                        .filter(|(_, c)| c.player == player && hears(c))
                    {
                        sends.push((i, RemoteKind::FireClient { player }));
                    }
                }
                RemoteKind::FireAllClients => {
                    for (i, _) in self.clients.iter().enumerate().filter(|(_, c)| hears(c)) {
                        sends.push((i, RemoteKind::FireAllClients));
                    }
                }
                RemoteKind::InvokeClient { player, call } => {
                    match self.clients.iter().position(|c| c.player == player) {
                        Some(i) => {
                            self.invoked.insert(call, i);
                            sends.push((i, RemoteKind::InvokeClient { player, call }));
                        }
                        None => self.fail_invoke(call, "Player is not connected"),
                    }
                }
                RemoteKind::Reply { call, ok } => {
                    if let Some((index, original)) = self.calls.remove(&call) {
                        sends.push((index, RemoteKind::Reply { call: original, ok }));
                    }
                }
                RemoteKind::FireServer | RemoteKind::InvokeServer { .. } => {}
            }
            // A client hears only of a remote it can see (one in
            // ServerStorage never reaches it), and instances in the
            // arguments it can't see arrive as nil, as Roblox delivers
            // them; an invoke it can't hear fails now rather than never.
            let mut refused = Vec::new();
            {
                let w = self.server.runtime().world();
                let dom = &w.dom;
                let clients = &self.clients;
                sends.retain(|(index, kind)| {
                    let source = &clients[*index].source;
                    let hidden = remote.is_some_and(|r| !source.visible(dom, r));
                    if let (true, RemoteKind::InvokeClient { call, .. }) = (hidden, kind) {
                        refused.push(*call);
                    }
                    !hidden
                });
                // The last takes the arguments; the others get copies.
                let mut args = Some(args);
                let n = sends.len();
                for (k, (index, kind)) in sends.drain(..).enumerate() {
                    let mut args = if k + 1 == n {
                        args.take().unwrap_or_default()
                    } else {
                        args.clone().unwrap_or_default()
                    };
                    let source = &clients[index].source;
                    for a in &mut args {
                        a.map_instances(&|id| source.visible(dom, id).then_some(id));
                    }
                    out.push((
                        index,
                        ToClient::Remote(RemoteMessage { remote, kind, args }),
                    ));
                }
            }
            for call in refused {
                self.fail_invoke(call, "RemoteFunction is not replicated");
            }
        }
    }

    /// Count down the invokes the scripts answered since the last call.
    fn note_answered(&mut self) {
        for ours in self.server.runtime().take_finished_invokes() {
            if let Some(&(index, _)) = self.calls.get(&ours)
                && let Some(link) = self.clients.get_mut(index)
            {
                link.waiting = link.waiting.saturating_sub(1);
            }
        }
    }

    /// A script's invoke of a client fails with `message` (it resumes
    /// with the error) and stops waiting for that client's answer.
    fn fail_invoke(&mut self, call: u64, message: &str) {
        self.invoked.remove(&call);
        self.server.runtime().deliver_reply(
            call,
            false,
            &[NetValue::String(message.as_bytes().to_vec())],
        );
        self.server.runtime().drain_deferred();
    }

    /// The transport can't give its client this message from
    /// [`ServerHost::outgoing`] (it isn't a Rook client): an invoke fails at
    /// once, as one to a player with no client does.
    pub fn refuse(&mut self, msg: &ToClient) {
        if let ToClient::Remote(RemoteMessage {
            kind: RemoteKind::InvokeClient { call, .. },
            ..
        }) = msg
        {
            self.fail_invoke(*call, "Player is not connected");
        }
    }

    /// Invokes client `client` made that the server's scripts haven't
    /// answered yet.
    pub fn pending_invokes(&mut self, client: usize) -> usize {
        self.note_answered();
        self.clients.get(client).map_or(0, |c| c.waiting)
    }

    /// Whether `id` names an instance that still exists (a client may name
    /// one the server destroyed and freed since).
    fn live(&self, id: InstanceId) -> bool {
        self.server.runtime().world().dom.is_live(id)
    }

    /// Answer client `index`'s invoke `call` with an error, after the
    /// answers already given; past [`MAX_PENDING_INVOKES`] waiting answers
    /// a flooding client's invoke goes unanswered.
    fn refuse_invoke(&mut self, index: usize, call: u64, message: &str) {
        let link = &mut self.clients[index];
        if link.refused >= MAX_PENDING_INVOKES {
            return;
        }
        link.refused += 1;
        let reply = RemoteMessage {
            remote: None,
            kind: RemoteKind::Reply { call, ok: false },
            args: vec![NetValue::String(message.as_bytes().to_vec())],
        };
        self.refusals.push((index, ToClient::Remote(reply)));
    }

    /// Take client `index`'s simulation of its character: the assembly of
    /// `part` moves there, as a script's move would, if its player's client
    /// owns it and `part` is the assembly's root (what a client poses): a
    /// pose of another member would move the root by that member's offset.
    /// One the server anchored is the server's: a pose the client
    /// sent before it heard so would undo the server's moves. Other clients see the move; the sender isn't sent its own
    /// move back (its later changes by the server's scripts do reach it).
    /// Physics writes fire no Changed signals, and neither does this.
    pub(super) fn apply_pose(
        &mut self,
        index: usize,
        player: InstanceId,
        part: InstanceId,
        cframe: rook_types::CFrame,
        [linear, angular]: [glam::Vec3; 2],
    ) {
        let mut w = self.server.runtime().world_mut();
        let root = rook_physics::assembly::Assembly::of(&w.dom, part).map(|a| a.root());
        if root != Some(part) || rook_lua::network_owner(&mut w, part) != Some(player) {
            return;
        }
        let start = w.dom.journal().end();
        let dom = &mut w.dom;
        let moved = rook_physics::assembly::move_part(dom, part, cframe)
            .and_then(|()| {
                rook_physics::assembly::set_velocity(dom, part, "AssemblyLinearVelocity", linear)
            })
            .and_then(|()| {
                rook_physics::assembly::set_velocity(dom, part, "AssemblyAngularVelocity", angular)
            });
        if let Err(e) = moved {
            tracing::warn!("a client's character move failed: {e}");
        }
        let source = &mut self.clients[index].source;
        for change in w.dom.journal().since(start) {
            if let rook_dom::Change::Property { id, property } = change
                && let Some(value) = w.dom.property(*id, *property)
            {
                source.echo(*id, *property, value);
            }
        }
    }

    pub fn deliver(&mut self, index: usize, msg: ToServer) {
        let Some(player) = self.player(index) else {
            return;
        };
        // What names an instance freed since is dropped; an invoke of one
        // is answered with an error.
        let named = match &msg {
            ToServer::Click { detector, .. } => [Some(*detector), None],
            ToServer::MoveTool { tool, parent, .. } => [Some(*tool), Some(*parent)],
            ToServer::ActivateTool(a) => [Some(a.tool), None],
            ToServer::Prompt(p) => [Some(p.prompt), None],
            ToServer::Pose { part, .. } => [Some(*part), None],
            ToServer::Remote(m) => [m.remote, None],
        };
        if named.into_iter().flatten().any(|id| !self.live(id)) {
            if let ToServer::Remote(RemoteMessage {
                kind: RemoteKind::InvokeServer { call },
                ..
            }) = msg
            {
                self.refuse_invoke(index, call, "RemoteFunction is not replicated");
            }
            return;
        }
        let rt = self.server.runtime();
        match msg {
            ToServer::Click { detector, event } => {
                if let Ok(ud) = rt.push_instance(player) {
                    rt.fire_event(detector, event, ud);
                    rt.drain_deferred();
                }
            }
            ToServer::MoveTool { tool, parent, grip } => {
                let made = rt.repeat_tool_move(player, tool, parent);
                rt.drain_deferred();
                if let (Some(server), Some(client)) = (made, grip) {
                    self.clients[index].source.adopt(server, client);
                }
            }
            ToServer::ActivateTool(activation) => {
                rt.deliver_tool_activation(Some(player), activation);
            }
            ToServer::Prompt(action) => rt.deliver_prompt_action(player, action),
            ToServer::Pose {
                part,
                cframe,
                linear,
                angular,
            } => self.apply_pose(index, player, part, cframe, [linear, angular]),
            ToServer::Remote(RemoteMessage { remote, kind, args }) => match kind {
                RemoteKind::FireServer => {
                    let event = remote.is_some_and(|r| {
                        matches!(
                            rt.world().dom.class_name(r),
                            "RemoteEvent" | "UnreliableRemoteEvent" | "TextChatService"
                        )
                    });
                    if let (Some(r), true) = (remote, event) {
                        rt.deliver_event(r, Some(player), &args);
                    }
                }
                RemoteKind::InvokeServer { call } => {
                    // Only a RemoteFunction answers; anything else would
                    // leave the caller waiting for good. A client with that
                    // many unanswered, or a server with that many in all,
                    // is refused more.
                    let function =
                        remote.filter(|&r| rt.world().dom.class_name(r) == "RemoteFunction");
                    self.note_answered();
                    let all: usize = self.clients.iter().map(|c| c.waiting).sum();
                    let refusal = match function {
                        None => Some("RemoteFunction is not replicated"),
                        Some(_) if self.clients[index].waiting >= MAX_PENDING_INVOKES => {
                            Some("Too many pending invokes")
                        }
                        Some(_) if all >= MAX_WAITING_INVOKES => Some("Server is busy"),
                        Some(_) => None,
                    };
                    if let Some(message) = refusal {
                        self.refuse_invoke(index, call, message);
                        return;
                    }
                    self.next_call += 1;
                    self.calls.insert(self.next_call, (index, call));
                    self.clients[index].waiting += 1;
                    if let Some(r) = function {
                        self.server.runtime().deliver_invoke(
                            r,
                            Some(player),
                            self.next_call,
                            &args,
                        );
                    }
                }
                RemoteKind::Reply { call, ok } => {
                    if self.invoked.get(&call) == Some(&index) {
                        self.invoked.remove(&call);
                        rt.deliver_reply(call, ok, &args);
                    }
                }
                RemoteKind::FireClient { .. }
                | RemoteKind::FireAllClients
                | RemoteKind::InvokeClient { .. } => {}
            },
        }
    }
}

/// Invokes one client may have waiting on the server's scripts.
pub const MAX_PENDING_INVOKES: usize = 256;
/// Invokes all clients together may have waiting on the server's scripts.
pub const MAX_WAITING_INVOKES: usize = 4096;

/// StarterPlayer's properties a joining Player copies, as (StarterPlayer
/// name, Player name).
pub const STARTER_PLAYER_COPIES: [(&str, &str); 12] = [
    ("CameraMaxZoomDistance", "CameraMaxZoomDistance"),
    ("CameraMinZoomDistance", "CameraMinZoomDistance"),
    ("CameraMode", "CameraMode"),
    ("DevCameraOcclusionMode", "DevCameraOcclusionMode"),
    ("DevComputerCameraMovementMode", "DevComputerCameraMode"),
    ("DevComputerMovementMode", "DevComputerMovementMode"),
    ("DevTouchCameraMovementMode", "DevTouchCameraMode"),
    ("DevTouchMovementMode", "DevTouchMovementMode"),
    ("EnableMouseLockOption", "DevEnableMouseLock"),
    ("AutoJumpEnabled", "AutoJumpEnabled"),
    ("HealthDisplayDistance", "HealthDisplayDistance"),
    ("NameDisplayDistance", "NameDisplayDistance"),
];
