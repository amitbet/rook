-- Rook DynApp sample world: built by a server script, so the package
-- carries no place file. Everything here is original.

local ws = workspace
ws.Gravity = 196.2

local function part(props)
	local p = Instance.new(props.Class or "Part")
	p.Anchored = props.Anchored ~= false
	p.TopSurface = Enum.SurfaceType.Smooth
	p.BottomSurface = Enum.SurfaceType.Smooth
	for k, v in pairs(props) do
		if k ~= "Class" and k ~= "Parent" then
			p[k] = v
		end
	end
	p.Parent = props.Parent or ws
	return p
end

part({ Name = "Ground", Size = Vector3.new(256, 4, 256), Position = Vector3.new(0, -2, 0),
	Color = Color3.fromRGB(92, 140, 84), Material = Enum.Material.Grass })

local spawn = part({ Class = "SpawnLocation", Name = "Spawn", Size = Vector3.new(12, 1, 12),
	Position = Vector3.new(0, 0.5, 0), Color = Color3.fromRGB(240, 240, 240) })
spawn.Neutral = true

-- A ring of pillars.
for i = 0, 11 do
	local a = i / 12 * math.pi * 2
	part({ Name = "Pillar", Size = Vector3.new(3, 10 + (i % 3) * 4, 3),
		Position = Vector3.new(math.cos(a) * 48, 5 + (i % 3) * 2, math.sin(a) * 48),
		Color = Color3.fromHSV(i / 12, 0.55, 0.9), Material = Enum.Material.SmoothPlastic })
end

-- A ramp up to a deck.
part({ Class = "WedgePart", Name = "Ramp", Size = Vector3.new(10, 8, 20),
	CFrame = CFrame.new(-30, 4, 20) * CFrame.Angles(0, math.pi, 0), Color = Color3.fromRGB(180, 140, 90),
	Material = Enum.Material.Wood })
part({ Name = "Deck", Size = Vector3.new(20, 1, 20), Position = Vector3.new(-30, 7.5, 0),
	Color = Color3.fromRGB(160, 120, 80), Material = Enum.Material.WoodPlanks })

-- A stack of loose blocks that physics can knock over.
local stack = Instance.new("Model")
stack.Name = "Stack"
stack.Parent = ws
for y = 0, 5 do
	for x = 0, 2 do
		part({ Parent = stack, Name = "Block", Anchored = false, Size = Vector3.new(2, 2, 2),
			Position = Vector3.new(24 + x * 2.05, 1 + y * 2.02, -20),
			Color = Color3.fromHSV((x + y) / 8, 0.7, 1) })
	end
end

-- Balls that drop in, roll and come back.
local balls = {}
for i = 1, 4 do
	balls[i] = part({ Shape = Enum.PartType.Ball, Name = "Ball", Anchored = false,
		Size = Vector3.new(3, 3, 3), Position = Vector3.new(-10 + i * 5, 30 + i * 4, -30),
		Color = Color3.fromRGB(230, 80 + i * 30, 60) })
end

-- A spinning platform, moved by this script every frame.
local spinner = part({ Name = "Spinner", Size = Vector3.new(16, 1, 4), Position = Vector3.new(30, 3, 25),
	Color = Color3.fromRGB(70, 120, 220), Material = Enum.Material.Neon })
local hub = spinner.CFrame

local RunService = game:GetService("RunService")
local t = 0
RunService.Heartbeat:Connect(function(dt)
	t += dt
	spinner.CFrame = hub * CFrame.Angles(0, t * 1.2, 0)
	for i, b in ipairs(balls) do
		if b.Position.Y < -20 or (b.Position - Vector3.new(0, 0, 0)).Magnitude > 140 then
			b.AssemblyLinearVelocity = Vector3.zero
			b.CFrame = CFrame.new(-10 + i * 5, 30, -30)
		end
	end
end)

print("Rook sample world ready")
