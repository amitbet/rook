use super::*;

use crate::session::host::ServerHost;
use crate::{DataModel, Options};

/// A deterministic generator (xorshift), so failures reproduce.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn f32(&mut self) -> f32 {
        // Any bit pattern but NaN (NaN != NaN would fail the comparisons;
        // `nan_round_trips_bit_for_bit` covers it).
        loop {
            let f = f32::from_bits(self.next() as u32);
            if !f.is_nan() {
                return f;
            }
        }
    }

    fn string(&mut self) -> String {
        let n = self.below(12);
        (0..n)
            .map(|_| char::from_u32(0x20 + self.below(0x3000) as u32).unwrap_or('?'))
            .collect()
    }

    fn id(&mut self) -> InstanceId {
        let index = self.below(1 << 20);
        let version = self.below(1000) * 2 + 1;
        InstanceId::from_ref(InstanceRef(version << 32 | index))
    }
}

fn v3(x: f32, y: f32, z: f32) -> rbx_types::Vector3 {
    rbx_types::Vector3::new(x, y, z)
}

fn rotated() -> CFrame {
    CFrame {
        position: Vec3::new(1.5, -2.0, 3e5),
        rotation: Mat3::from_rotation_y(0.3) * Mat3::from_rotation_x(-1.1),
    }
}

/// One of every kind of value.
fn every_value() -> Vec<Value> {
    let mut attributes = rook_types::Attributes::default();
    attributes.insert("n".into(), rbx_types::Variant::Float64(2.5));
    attributes.insert("s".into(), rbx_types::Variant::String("hi".into()));
    let mut colors = rook_types::MaterialColors::new();
    colors.set_color(
        rook_types::TerrainMaterials::Grass,
        rook_types::Color3uint8::new(1, 2, 3),
    );
    // MaterialColors travels as Roblox's 69 bytes, every material's color:
    // one that only states some decodes with the others' defaults filled
    // in (equal colors, not an equal map).
    let colors = rook_types::MaterialColors::decode(&colors.encode()).expect("decodes");
    vec![
        Value::Axes(rook_types::Axes::from_bits(0b101).expect("axes")),
        Value::BinaryString(b"\0\x01bin"[..].into()),
        Value::Bool(true),
        Value::Bool(false),
        Value::BrickColor(rook_types::BrickColor::from_number(194).expect("brick")),
        Value::CFrame(CFrame::IDENTITY),
        Value::CFrame(rotated()),
        Value::Color3(Color3::new(0.1, 2.0, -0.5)),
        Value::Color3uint8(rook_types::Color3uint8::new(9, 8, 7)),
        Value::ColorSequence(rook_types::ColorSequence {
            keypoints: vec![
                rook_types::ColorSequenceKeypoint::new(0.0, rbx_types::Color3::new(1.0, 0.0, 0.0)),
                rook_types::ColorSequenceKeypoint::new(1.0, rbx_types::Color3::new(0.0, 0.0, 1.0)),
            ],
        }),
        Value::Content(rook_types::Content::none()),
        Value::Content(rook_types::Content::from_uri("rbxassetid://12")),
        Value::Content(rook_types::Content::from_referent(rbx_types::Ref::some(
            0x1234_5678_9abc_def0_1122_3344_5566_7788,
        ))),
        Value::ContentId("rbxasset://textures/a.png".into()),
        Value::Enum(7),
        Value::EnumItem {
            enum_type: "Material".into(),
            value: 256,
        },
        Value::Faces(rook_types::Faces::from_bits(0b11_0001).expect("faces")),
        Value::Float32(-0.0),
        Value::Float32(f32::INFINITY),
        Value::Float64(1e300),
        Value::Font(rook_types::Font {
            family: "rbxasset://fonts/families/GothamSSm.json".into(),
            weight: rook_types::FontWeight::Bold,
            style: rook_types::FontStyle::Italic,
            cached_face_id: Some("rbxasset://fonts/a.otf".into()),
        }),
        Value::Font(rook_types::Font::default()),
        Value::Int32(i32::MIN),
        Value::Int64(i64::MAX),
        Value::MaterialColors(colors),
        Value::NetAssetRef(rook_types::NetAssetRef::new(b"asset".to_vec())),
        Value::NumberRange(rook_types::NumberRange::new(1.0, 2.0)),
        Value::NumberSequence(rook_types::NumberSequence {
            keypoints: vec![
                rook_types::NumberSequenceKeypoint::new(0.0, 1.0, 0.5),
                rook_types::NumberSequenceKeypoint::new(1.0, 3.0, 0.0),
            ],
        }),
        Value::OptionalCFrame(None),
        Value::OptionalCFrame(Some(rotated())),
        Value::PhysicalProperties(rook_types::PhysicalProperties::Default),
        Value::PhysicalProperties(rook_types::PhysicalProperties::Custom(
            rook_types::CustomPhysicalProperties::new(0.7, 0.3, 0.5, 1.0, 1.0, 0.2),
        )),
        Value::Ray(rook_types::Ray::new(v3(1.0, 2.0, 3.0), v3(0.0, -1.0, 0.0))),
        Value::Rect(rook_types::Rect::new(
            rbx_types::Vector2::new(0.0, 1.0),
            rbx_types::Vector2::new(2.0, 3.0),
        )),
        Value::Ref(None),
        Value::Ref(Some(InstanceRef(3 << 32 | 77))),
        Value::Region3(rook_types::Region3::new(
            v3(-1.0, -2.0, -3.0),
            v3(1.0, 2.0, 3.0),
        )),
        Value::Region3int16(rook_types::Region3int16::new(
            rook_types::Vector3int16::new(-1, -2, -3),
            rook_types::Vector3int16::new(i16::MAX, 2, i16::MIN),
        )),
        Value::SecurityCapabilities(rook_types::SecurityCapabilities::from_bits(u64::MAX)),
        Value::SharedString(rook_types::SharedString::new(b"shared".to_vec())),
        Value::String("héllo".into()),
        Value::Tags(vec!["a".to_owned(), "b c".to_owned()].into()),
        Value::UDim(UDim::new(0.5, -10)),
        Value::UDim2(UDim2 {
            x: UDim::new(1.0, 2),
            y: UDim::new(-0.25, i32::MAX),
        }),
        Value::UniqueId(rook_types::UniqueId::new(1, 2, -3)),
        Value::Vector2(Vector2(glam::Vec2::new(1.0, -1.0))),
        Value::Vector2int16(rook_types::Vector2int16::new(-5, 5)),
        Value::Vector3(Vector3(Vec3::new(1.0, 2.0, 3.0))),
        Value::Vector3int16(rook_types::Vector3int16::new(1, -2, 3)),
        Value::Attributes(attributes),
    ]
}

/// An item of enum `e` (by index), the `i`th it has (wrapping).
fn valid_enum_item(e: u16, i: usize) -> NetValue {
    let info = rook_reflection::database().enum_info(EnumId(e));
    NetValue::EnumItem(EnumId(e), info.items[i % info.items.len()].1)
}

fn every_net_value() -> Vec<NetValue> {
    let mut v = vec![
        NetValue::Nil,
        NetValue::Bool(true),
        NetValue::Bool(false),
        NetValue::Number(0.0),
        NetValue::Number(-0.0),
        NetValue::Number(42.0),
        NetValue::Number(-7.0),
        NetValue::Number(0.5),
        NetValue::Number(9_007_199_254_740_993.0),
        NetValue::Number(f64::NEG_INFINITY),
        NetValue::String(b"text \xff".to_vec()),
        NetValue::Buffer(vec![0, 1, 2]),
        NetValue::Vector3([1.0, 2.0, 3.0]),
        NetValue::Instance(InstanceId::from_ref(InstanceRef(1 << 32 | 5))),
        valid_enum_item(3, 1),
    ];
    v.extend(every_value().into_iter().map(NetValue::Data));
    let table = NetValue::Table(vec![
        (NetValue::Number(1.0), NetValue::String(b"one".to_vec())),
        (
            NetValue::String(b"nested".to_vec()),
            NetValue::Table(vec![(NetValue::Bool(true), NetValue::Vector3([0.0; 3]))]),
        ),
    ]);
    v.push(table);
    v
}

fn node(rng: &mut Rng, depth: u32) -> Node {
    let mut attributes = Attributes::default();
    attributes.insert("Speed".into(), Value::Float64(16.0));
    attributes.insert("Color".into(), Value::Color3(Color3::new(1.0, 0.0, 0.0)));
    let db = rook_reflection::database();
    let part = db.class_by_name("Part").expect("Part").id;
    let size = db.find_property(part, "Size").expect("Size").id;
    Node {
        id: rng.id(),
        class: if depth == 1 {
            NodeClass::Unknown("SomeFutureClass".into())
        } else {
            NodeClass::Known(part)
        },
        name: rng.string(),
        properties: (every_value().into_iter())
            .map(|v| (size, v))
            .take(if depth == 0 { usize::MAX } else { 2 })
            .collect(),
        attributes,
        tags: vec!["Tagged".into()],
        children: if depth < 2 {
            vec![node(rng, depth + 1), node(rng, depth + 1)]
        } else {
            Vec::new()
        },
    }
}

fn grid() -> Grid {
    let mut grid = Grid::new();
    let rock = Voxel::new(TerrainMaterial::Rock, 255);
    grid.put_stored_chunk(IVec3::new(-1, 0, 2), StoredChunk::Uniform(rock));
    for x in 0..8 {
        grid.set(
            IVec3::new(x, x, 3),
            Voxel::new(TerrainMaterial::Grass, x as u8 * 30),
        );
    }
    let wet = Voxel {
        material: TerrainMaterial::Sand,
        occupancy: 100,
        water: 50,
    };
    grid.set(IVec3::new(40, 1, 1), wet);
    grid
}

fn every_update() -> Vec<Update> {
    let mut rng = Rng(7);
    let property = PropertyId(5);
    let mut out = vec![
        Update::Place {
            parent: rng.id(),
            tree: node(&mut rng, 0),
        },
        Update::Adopt {
            server: rng.id(),
            client: rng.id(),
        },
        Update::Hide(rng.id()),
        Update::Destroying(rng.id()),
        Update::Name {
            id: rng.id(),
            name: "Renamed".into(),
        },
        Update::Attribute {
            id: rng.id(),
            name: "Gone".into(),
            value: None,
        },
        Update::Attribute {
            id: rng.id(),
            name: "Here".into(),
            value: Some(Value::Int32(3)),
        },
        Update::Voxels {
            id: rng.id(),
            bounds: Bounds {
                min: IVec3::new(-40, 0, 2),
                max: IVec3::new(41, 8, 99),
            },
            voxels: grid(),
        },
        Update::TagAdded {
            id: rng.id(),
            tag: "T".into(),
        },
        Update::TagRemoved {
            id: rng.id(),
            tag: "T".into(),
        },
    ];
    out.extend(every_value().into_iter().map(|value| Update::Property {
        id: rng.id(),
        property,
        value,
    }));
    out
}

fn every_remote() -> Vec<RemoteMessage> {
    let mut rng = Rng(11);
    let kinds = [
        RemoteKind::FireServer,
        RemoteKind::FireClient { player: rng.id() },
        RemoteKind::FireAllClients,
        RemoteKind::InvokeServer { call: 9 },
        RemoteKind::InvokeClient {
            player: rng.id(),
            call: u64::MAX,
        },
        RemoteKind::Reply { call: 3, ok: false },
    ];
    kinds
        .into_iter()
        .enumerate()
        .map(|(i, kind)| RemoteMessage {
            remote: (i % 2 == 0).then(|| rng.id()),
            kind,
            args: every_net_value(),
        })
        .collect()
}

fn every_to_client() -> Vec<ToClient> {
    let mut rng = Rng(3);
    let mut out: Vec<ToClient> = every_remote().into_iter().map(ToClient::Remote).collect();
    out.extend([
        ToClient::Updates {
            time: 12.25,
            updates: every_update(),
        },
        ToClient::Updates {
            time: 0.0,
            updates: Vec::new(),
        },
        ToClient::Effects(vec![
            (rng.id(), EffectCall::Emit(20)),
            (rng.id(), EffectCall::Clear),
            (rng.id(), EffectCall::TextureOffset(0.25)),
            (rng.id(), EffectCall::Line(Vec3::X, Vec3::NEG_Y)),
        ]),
        ToClient::ActivateTool(ToolActivation {
            tool: rng.id(),
            activated: true,
        }),
        ToClient::Owned(OwnedHere {
            parts: vec![rng.id(), rng.id()],
            character: false,
        }),
        ToClient::Owned(OwnedHere::default()),
    ]);
    out
}

fn every_to_server() -> Vec<ToServer> {
    let mut rng = Rng(5);
    let mut out: Vec<ToServer> = every_remote().into_iter().map(ToServer::Remote).collect();
    for kind in ClickKind::ALL {
        out.push(ToServer::Click {
            detector: rng.id(),
            event: kind.event(),
        });
    }
    for kind in [
        PromptActionKind::HoldBegan,
        PromptActionKind::HoldEnded,
        PromptActionKind::Triggered,
        PromptActionKind::TriggerEnded,
    ] {
        out.push(ToServer::Prompt(PromptAction {
            prompt: rng.id(),
            kind,
        }));
    }
    out.extend([
        ToServer::MoveTool {
            tool: rng.id(),
            parent: rng.id(),
            grip: None,
        },
        ToServer::MoveTool {
            tool: rng.id(),
            parent: rng.id(),
            grip: Some(rng.id()),
        },
        ToServer::ActivateTool(ToolActivation {
            tool: rng.id(),
            activated: false,
        }),
        ToServer::Pose {
            part: rng.id(),
            cframe: rotated(),
            linear: Vec3::new(0.0, -9.0, 16.0),
            angular: Vec3::ZERO,
        },
        ToServer::Pose {
            part: rng.id(),
            cframe: CFrame::from_position(Vec3::new(0.0, 3.0, 0.0)),
            linear: Vec3::ZERO,
            angular: Vec3::ZERO,
        },
    ]);
    out
}

fn sample_joined() -> Joined {
    let mut server = DataModel::new(&Options::default()).expect("server");
    server.start();
    server
        .run_extra_script(
            r#"
            local p = Instance.new("Part")
            p.Name = "Block"
            p.Size = Vector3.new(4, 1, 2)
            p.CFrame = CFrame.new(1, 2, 3) * CFrame.Angles(0, 0.5, 0)
            p:SetAttribute("Points", 10)
            game:GetService("CollectionService"):AddTag(p, "Scored")
            p.Parent = workspace
            Instance.new("RemoteEvent", game:GetService("ReplicatedStorage")).Name = "Ping"
            "#,
        )
        .expect("script");
    let mut host = ServerHost::new(server);
    host.join("Tester", -1).expect("join").1
}

#[test]
fn joined_round_trips() {
    let joined = sample_joined();
    let bytes = encode_joined(&joined);
    let back = decode_joined(&bytes).expect("decodes");
    assert_eq!(back.snapshot, joined.snapshot);
    assert_eq!(back.player, joined.player);
    assert_eq!(back.signal_behavior, joined.signal_behavior);
    assert_eq!(encode_joined(&back), bytes);

    let mut synthetic = joined;
    synthetic.snapshot.root = node(&mut Rng(1), 0);
    synthetic.signal_behavior = SignalBehavior::Immediate;
    let bytes = encode_joined(&synthetic);
    let back = decode_joined(&bytes).expect("decodes");
    assert_eq!(back.snapshot, synthetic.snapshot);
    assert_eq!(back.signal_behavior, SignalBehavior::Immediate);
}

#[test]
fn every_to_client_message_round_trips() {
    let messages = every_to_client();
    let bytes = encode_to_client(&messages);
    let back = decode_to_client(&bytes).expect("decodes");
    assert_eq!(format!("{back:?}"), format!("{messages:?}"));
    assert_eq!(encode_to_client(&back), bytes);
    // Each alone too, so one kind can't hide behind another.
    for m in &messages {
        let bytes = encode_to_client(std::slice::from_ref(m));
        let back = decode_to_client(&bytes).expect("decodes");
        assert_eq!(format!("{:?}", back[0]), format!("{m:?}"));
    }
}

#[test]
fn every_to_server_message_round_trips() {
    let messages = every_to_server();
    let bytes = encode_to_server(&messages);
    assert_eq!(decode_to_server(&bytes).expect("decodes"), messages);
    for m in &messages {
        let bytes = encode_to_server(std::slice::from_ref(m));
        assert_eq!(
            decode_to_server(&bytes).expect("decodes"),
            std::slice::from_ref(m)
        );
    }
}

#[test]
fn values_round_trip_bit_for_bit() {
    for value in every_value() {
        let update = Update::Property {
            id: InstanceId::from_ref(InstanceRef(1 << 32 | 1)),
            property: PropertyId(0),
            value: value.clone(),
        };
        let msg = [ToClient::Updates {
            time: 1.0,
            updates: vec![update.clone()],
        }];
        let bytes = encode_to_client(&msg);
        let back = decode_to_client(&bytes).expect("decodes");
        let ToClient::Updates { updates, .. } = &back[0] else {
            panic!("not updates");
        };
        assert_eq!(updates[0], update, "{value:?}");
        assert_eq!(encode_to_client(&back), bytes, "{value:?}");
    }
}

#[test]
fn nan_round_trips_bit_for_bit() {
    let odd_nan = f32::from_bits(0x7fc0_1234);
    let messages = [ToServer::Pose {
        part: InstanceId::from_ref(InstanceRef(1 << 32 | 2)),
        cframe: CFrame::from_position(Vec3::splat(odd_nan)),
        linear: Vec3::splat(f32::NAN),
        angular: Vec3::ZERO,
    }];
    let bytes = encode_to_server(&messages);
    let back = decode_to_server(&bytes).expect("decodes");
    let ToServer::Pose { cframe, .. } = back[0] else {
        panic!("not a pose");
    };
    assert_eq!(cframe.position.x.to_bits(), odd_nan.to_bits());
    assert_eq!(encode_to_server(&back), bytes);
}

#[test]
fn axis_aligned_rotations_take_one_byte() {
    let mut seen = 0;
    for x in 0..6u8 {
        for y in 0..6u8 {
            if x / 2 == y / 2 {
                continue;
            }
            seen += 1;
            let rotation = axis_rotation(x, y);
            assert!((rotation.determinant() - 1.0).abs() < 1e-6);
            let cf = CFrame {
                position: Vec3::ONE,
                rotation,
            };
            let mut w = Vec::new();
            put_cframe(&mut w, &cf);
            assert_eq!(w.len(), 13, "{rotation:?}");
            let mut r = Reader {
                buf: &w,
                pos: 0,
                net_depth: 0,
                budget: usize::MAX,
            };
            assert_eq!(r.cframe().expect("decodes"), cf);
        }
    }
    assert_eq!(seen, 24);
    // CFrame.Angles(0, math.pi / 2, 0) is not exactly axis-aligned in f32.
    let mut w = Vec::new();
    put_cframe(
        &mut w,
        &CFrame::angles(0.0, std::f32::consts::FRAC_PI_2, 0.0),
    );
    assert_eq!(w.len(), 13 + 36);
    // A -0.0 in a rotation keeps its sign.
    let mut m = Mat3::IDENTITY;
    m.x_axis.y = -0.0;
    let mut w = Vec::new();
    put_cframe(
        &mut w,
        &CFrame {
            position: Vec3::ZERO,
            rotation: m,
        },
    );
    assert_eq!(w.len(), 13 + 36);
}

#[test]
fn terrain_keeps_how_chunks_are_stored() {
    let grid = grid();
    let mut w = Vec::new();
    put_grid(&mut w, &grid);
    let mut r = Reader {
        buf: &w,
        pos: 0,
        net_depth: 0,
        budget: usize::MAX,
    };
    let back = r.grid().expect("decodes");
    assert_eq!(back, grid);
    assert_eq!(back.voxel(IVec3::new(40, 1, 1)).water, 50);
    // A dense chunk of few runs stays small.
    assert!(w.len() < 200, "{} bytes", w.len());
}

#[test]
fn random_net_values_round_trip() {
    fn random(rng: &mut Rng, depth: u32) -> NetValue {
        match rng.below(if depth > 4 { 9 } else { 10 }) {
            0 => NetValue::Nil,
            1 => NetValue::Bool(rng.below(2) == 0),
            2 => NetValue::Number(f64::from(rng.f32())),
            3 => NetValue::Number(rng.below(1 << 40) as f64 - (1u64 << 39) as f64),
            4 => NetValue::String(rng.string().into_bytes()),
            5 => NetValue::Vector3([rng.f32(), rng.f32(), rng.f32()]),
            6 => NetValue::Instance(rng.id()),
            7 => NetValue::Data(Value::CFrame(CFrame {
                position: Vec3::new(rng.f32(), rng.f32(), rng.f32()),
                rotation: Mat3::from_rotation_z(rng.f32() % 7.0),
            })),
            8 => valid_enum_item(rng.below(10) as u16, rng.below(100) as usize),
            _ => NetValue::Table(
                (0..rng.below(5))
                    .map(|_| (random(rng, depth + 1), random(rng, depth + 1)))
                    .collect(),
            ),
        }
    }
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for _ in 0..500 {
        let args = (0..rng.below(6)).map(|_| random(&mut rng, 0)).collect();
        let msg = [ToServer::Remote(RemoteMessage {
            remote: Some(rng.id()),
            kind: RemoteKind::FireServer,
            args,
        })];
        let bytes = encode_to_server(&msg);
        assert_eq!(decode_to_server(&bytes).expect("decodes"), msg);
    }
}

#[test]
fn every_truncation_fails_cleanly() {
    let client = encode_to_client(&every_to_client());
    for n in 0..client.len() {
        assert!(decode_to_client(&client[..n]).is_err(), "{n} bytes");
    }
    let server = encode_to_server(&every_to_server());
    for n in 0..server.len() {
        assert!(decode_to_server(&server[..n]).is_err(), "{n} bytes");
    }
    let joined = encode_joined(&sample_joined());
    for n in (0..joined.len()).step_by(7) {
        assert!(decode_joined(&joined[..n]).is_err(), "{n} bytes");
    }
}

#[test]
fn corrupted_frames_never_panic() {
    let frames = [
        encode_to_client(&every_to_client()),
        encode_to_server(&every_to_server()),
    ];
    let mut rng = Rng(42);
    for _ in 0..20_000 {
        let mut f = frames[rng.below(2) as usize].clone();
        for _ in 0..=rng.below(4) {
            let at = rng.below(f.len() as u64) as usize;
            f[at] = match rng.below(3) {
                0 => rng.next() as u8,
                1 => 0xff,
                _ => f[at] ^ (1 << rng.below(8)),
            };
        }
        // Errors are fine; panics and huge allocations are not.
        let _ = decode_to_client(&f);
        let _ = decode_to_server(&f);
        let _ = decode_joined(&f);
    }
    // Pure noise, with a valid header.
    for _ in 0..20_000 {
        let n = rng.below(64) as usize;
        let mut f: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
        if f.len() >= 2 {
            f[0] = VERSION;
            f[1] = 2 + rng.below(2) as u8;
        }
        let _ = decode_to_client(&f);
        let _ = decode_to_server(&f);
    }
}

#[test]
fn hostile_counts_and_nesting_are_refused() {
    // A count far beyond the frame's bytes.
    let mut f = vec![VERSION, KIND_TO_SERVER];
    put_var(&mut f, u64::MAX >> 1);
    assert_eq!(decode_to_server(&f), Err(WireError::Truncated));

    // A remote argument nested past the limit.
    let mut f = vec![VERSION, KIND_TO_SERVER, 1, 0, 0, 0, 1];
    for _ in 0..=MAX_NET_DEPTH {
        f.extend_from_slice(&[net::TABLE, 1, net::NIL]);
    }
    f.push(net::NIL);
    assert_eq!(decode_to_server(&f), Err(WireError::TooDeep));

    // An overlong varint.
    let mut f = vec![VERSION, KIND_TO_SERVER];
    f.extend_from_slice(&[0xff; 11]);
    assert!(decode_to_server(&f).is_err());

    // Ids outside the database.
    let db = rook_reflection::database();
    let mut f = vec![VERSION, KIND_TO_SERVER, 1, 0, 0, 0, 1, net::ENUM_ITEM];
    put_var(&mut f, db.enums().len() as u64);
    f.push(0);
    assert_eq!(decode_to_server(&f), Err(WireError::Invalid("enum")));
    let mut f = vec![VERSION, KIND_TO_CLIENT, 1, 1];
    f.extend_from_slice(&0f64.to_le_bytes());
    f.extend_from_slice(&[1, update::PROPERTY, 1, 1]);
    put_var(&mut f, db.property_count() as u64);
    f.extend_from_slice(&[tag::BOOL, 1]);
    assert_eq!(
        decode_to_client(&f).err(),
        Some(WireError::Invalid("property"))
    );

    // Terrain runs that overflow a chunk, and too many dense chunks.
    let mut f = vec![VERSION, KIND_TO_CLIENT, 1, 1];
    f.extend_from_slice(&0f64.to_le_bytes());
    f.extend_from_slice(&[1, update::VOXELS, 1, 1, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1]);
    put_var(&mut f, CHUNK_LEN as u64 + 1);
    f.extend_from_slice(&[0, 0, 0]);
    assert_eq!(
        decode_to_client(&f).err(),
        Some(WireError::Invalid("terrain run"))
    );
    // Many dense chunks decode, as they encode (terrain is the client's
    // to hold, whatever its size).
    let chunks = 2000u32;
    let mut f = vec![VERSION, KIND_TO_CLIENT, 1, 1];
    f.extend_from_slice(&0f64.to_le_bytes());
    f.extend_from_slice(&[1, update::VOXELS, 1, 1, 0, 0, 0, 0, 0, 0]);
    put_var(&mut f, u64::from(chunks));
    for i in 0..chunks {
        put_ivec3(&mut f, IVec3::new(i as i32, 0, 0));
        f.push(1);
        put_var(&mut f, CHUNK_LEN as u64);
        f.extend_from_slice(&[2, 255, 0]);
    }
    assert!(decode_to_client(&f).is_ok());

    // An enum item its enum doesn't have.
    let material = db.enum_by_name("Material").expect("Material").id;
    let mut f = vec![VERSION, KIND_TO_SERVER, 1, 0, 0, 0, 1, net::ENUM_ITEM];
    put_var(&mut f, u64::from(material.0));
    put_var(&mut f, 123_456);
    assert_eq!(decode_to_server(&f), Err(WireError::Invalid("enum item")));
}

#[test]
fn mismatched_peers_fail_clearly() {
    let mut f = encode_to_server(&[]);
    assert_eq!(decode_to_server(&f), Ok(Vec::new()));
    f[0] = VERSION + 1;
    assert_eq!(
        decode_to_server(&f),
        Err(WireError::Version {
            got: VERSION + 1,
            want: VERSION
        })
    );
    let f = encode_to_client(&[]);
    assert!(matches!(
        decode_to_server(&f),
        Err(WireError::Kind { got: 2, .. })
    ));
    let mut f = encode_joined(&sample_joined());
    f[2] ^= 1;
    assert!(matches!(decode_joined(&f), Err(WireError::Database { .. })));
    let mut f = encode_to_server(&[]);
    f.push(0);
    assert_eq!(decode_to_server(&f), Err(WireError::Trailing(1)));
}

#[test]
fn fingerprint_is_stable_within_a_build() {
    assert_eq!(database_fingerprint(), database_fingerprint());
    assert_ne!(database_fingerprint(), Fnv::default().0);
}

#[test]
fn nested_counts_claiming_the_same_bytes_run_out_of_budget() {
    // Each table says it holds as many entries as the bytes left allow,
    // but holds one: what they'd reserve together is many times the frame.
    let depth = MAX_NET_DEPTH - 1;
    let size = 256 << 10;
    let mut f = vec![VERSION, KIND_TO_SERVER, 1, 0, 0, 0, 1];
    for level in 0..depth {
        f.push(net::TABLE);
        let left = size - f.len() - 16 - 3 * (depth - level) as usize;
        put_var(&mut f, (left / 2) as u64);
        f.push(net::NIL);
    }
    f.push(net::NIL);
    f.resize(size, net::NIL);
    assert_eq!(
        decode_to_server(&f),
        Err(WireError::Invalid(
            "frame contents (more than its size allows)"
        ))
    );
}

#[test]
fn what_encodes_decodes_however_large() {
    // Thousands of attributes, and a tree thousands of levels deep.
    let mut attributes = Vec::new();
    for i in 0..5000 {
        attributes.push((format!("a{i}"), Value::Float64(f64::from(i))));
    }
    let leaf = |depth: usize| Node {
        id: InstanceId::from_ref(InstanceRef(1 << 32 | depth as u64)),
        class: NodeClass::Unknown("Folder".into()),
        name: format!("n{depth}"),
        properties: Vec::new(),
        attributes: Attributes::default(),
        tags: Vec::new(),
        children: Vec::new(),
    };
    let mut tree = leaf(0);
    tree.attributes = Attributes::from_vec(attributes);
    for depth in 1..5000 {
        let mut parent = leaf(depth);
        parent.children.push(tree);
        tree = parent;
    }
    let mut joined = sample_joined();
    joined.snapshot.services.push(("Deep".into(), tree));
    let bytes = encode_joined(&joined);
    let back = decode_joined(&bytes).expect("decodes");
    assert_eq!(back.snapshot, joined.snapshot);
    // Dropped without recursing as deep (the test thread's stack is small).
    let mut node = back.snapshot.services.into_iter().last().expect("deep").1;
    while let Some(child) = node.children.pop() {
        node = child;
    }
    let mut node = joined.snapshot.services.pop().expect("deep").1;
    while let Some(child) = node.children.pop() {
        node = child;
    }
}

#[test]
fn large_frames_split_and_join() {
    let big: Vec<u8> = (0..(MAX_PIECE * 2 + 17)).map(|i| i as u8).collect();
    let pieces = split(big.clone());
    assert_eq!(pieces.len(), 3);
    assert!(pieces.iter().all(|p| p.len() <= MAX_PIECE));
    let mut joiner = Reassembler::new(4 << 20);
    let mut out = Vec::new();
    for p in &pieces {
        if let Some(frame) = joiner.push(p).expect("joins") {
            out.push(frame.into_owned());
        }
    }
    assert_eq!(out, [big]);
    // A small frame is itself.
    let small = encode_to_client(&[]);
    assert_eq!(split(small.clone()), std::slice::from_ref(&small));
    assert_eq!(
        joiner.push(&small).expect("whole").as_deref(),
        Some(&small[..])
    );
    // Over the limit, or a frame cutting into a piece's frame, fails.
    let mut joiner = Reassembler::new(MAX_PIECE);
    assert!(joiner.push(&pieces[0]).expect("first").is_none());
    assert!(joiner.push(&pieces[1]).is_err());
    let mut joiner = Reassembler::new(4 << 20);
    assert!(joiner.push(&pieces[0]).expect("first").is_none());
    assert!(joiner.push(&small).is_err());
    assert!(joiner.push(&small).is_ok(), "starts over");
}

#[test]
fn the_reassembler_holds_every_message_to_its_limits() {
    // A whole frame over the limit fails too.
    let mut joiner = Reassembler::new(4);
    assert!(joiner.push(b"12345678").is_err());
    assert!(joiner.push(b"1234").is_ok());
    // An empty piece, or one bigger than `split` makes, fails and drops
    // what was being joined.
    let mut joiner = Reassembler::new(4 << 20);
    assert!(
        joiner
            .push(&[VERSION, KIND_PIECE, 0, 1, 2])
            .expect("piece")
            .is_none()
    );
    assert!(joiner.push(&[VERSION, KIND_PIECE, 0]).is_err());
    assert!(
        joiner
            .push(&[VERSION, KIND_PIECE, 1, 3, 4])
            .expect("alone")
            .as_deref()
            == Some(&[3, 4][..]),
        "the frame before was dropped"
    );
    let mut oversized = vec![VERSION, KIND_PIECE, 1];
    oversized.resize(MAX_PIECE + 1, 0);
    assert!(joiner.push(&oversized).is_err());
    // A frame over the limit, piece by piece.
    let mut joiner = Reassembler::new(4);
    assert!(
        joiner
            .push(&[VERSION, KIND_PIECE, 0, 1, 2])
            .expect("piece")
            .is_none()
    );
    assert!(joiner.push(&[VERSION, KIND_PIECE, 1, 3, 4, 5]).is_err());
    // `reset` forgets a frame half joined.
    assert!(
        joiner
            .push(&[VERSION, KIND_PIECE, 0, 1, 2])
            .expect("piece")
            .is_none()
    );
    joiner.reset();
    assert_eq!(
        joiner
            .push(&[VERSION, KIND_PIECE, 1, 3])
            .expect("alone")
            .as_deref(),
        Some(&[3][..])
    );
}

#[test]
fn a_large_frames_budget_saturates() {
    assert_eq!(budget(0), BUDGET_BASE);
    assert_eq!(budget(usize::MAX / 2), usize::MAX);
    assert_eq!(budget(usize::MAX - 1), usize::MAX);
}

#[test]
fn a_remote_value_naming_an_unknown_enum_item_is_refused() {
    let item = |value| {
        let m = ToServer::Remote(RemoteMessage {
            remote: None,
            kind: RemoteKind::FireServer,
            args: vec![NetValue::Data(Value::EnumItem {
                enum_type: "Material".into(),
                value,
            })],
        });
        decode_to_server(&encode_to_server(&[m]))
    };
    let plastic = rook_reflection::database()
        .enum_by_name("Material")
        .and_then(|e| e.items.iter().find(|(n, _)| *n == "Plastic"))
        .map(|&(_, v)| v)
        .expect("Plastic");
    assert!(item(plastic).is_ok());
    assert_eq!(item(123_456).err(), Some(WireError::Invalid("enum item")));
}
