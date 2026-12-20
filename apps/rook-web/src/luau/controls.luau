-- Rook web: an orbit camera and WASD walking for the local character, run
-- as a LocalScript when the player joins. Rook's own, written for the
-- page: Roblox's PlayerModule (what the native player runs with Roblox's
-- client packages) is Roblox's and the page doesn't ship it.

local Players = game:GetService("Players")
local RunService = game:GetService("RunService")
local UserInputService = game:GetService("UserInputService")

local player = Players.LocalPlayer

-- Radians per pixel of mouse movement, and per second with the arrow keys.
local MOUSE_TURN = 0.008
local KEY_TURN = 2.5

local yaw, pitch, zoom = 0, -0.35, 18
local turning = false

UserInputService.InputBegan:Connect(function(input)
	if input.UserInputType == Enum.UserInputType.MouseButton2 then
		-- Held in place while turning, as Roblox's camera holds it: the
		-- page then sends the mouse's movement as Delta.
		turning = true
		UserInputService.MouseBehavior = Enum.MouseBehavior.LockCurrentPosition
	end
end)

UserInputService.InputEnded:Connect(function(input)
	if input.UserInputType == Enum.UserInputType.MouseButton2 then
		turning = false
		UserInputService.MouseBehavior = Enum.MouseBehavior.Default
	end
end)

UserInputService.InputChanged:Connect(function(input, processed)
	if input.UserInputType == Enum.UserInputType.MouseMovement and turning then
		yaw -= input.Delta.X * MOUSE_TURN
		pitch = math.clamp(pitch - input.Delta.Y * MOUSE_TURN, -1.4, 1.2)
	elseif input.UserInputType == Enum.UserInputType.MouseWheel and not processed then
		zoom = math.clamp(zoom - input.Position.Z * 2, 4, 80)
	end
end)

local function held(key)
	return if UserInputService:IsKeyDown(key) then 1 else 0
end

RunService:BindToRenderStep("RookWebControls", 200, function(dt)
	yaw += (held(Enum.KeyCode.Left) - held(Enum.KeyCode.Right)) * KEY_TURN * dt
	local facing = CFrame.Angles(0, yaw, 0)
	local character = player.Character
	local humanoid = character and character:FindFirstChildOfClass("Humanoid")
	local root = character and character:FindFirstChild("HumanoidRootPart")
	if humanoid and not UserInputService:GetFocusedTextBox() then
		local forward = held(Enum.KeyCode.W) + held(Enum.KeyCode.Up) - held(Enum.KeyCode.S) - held(Enum.KeyCode.Down)
		local right = held(Enum.KeyCode.D) - held(Enum.KeyCode.A)
		local move = facing.LookVector * forward + facing.RightVector * right
		humanoid:Move(if move.Magnitude > 0 then move.Unit else Vector3.zero, false)
		if held(Enum.KeyCode.Space) == 1 then
			humanoid.Jump = true
		end
	end
	-- Scriptable, so the page draws this camera; set each frame, since a
	-- spawning character points the camera at itself again.
	local camera = workspace.CurrentCamera
	camera.CameraType = Enum.CameraType.Scriptable
	local focus = if root then root.Position + Vector3.new(0, 1.5, 0) else Vector3.new(0, 6, 0)
	local look = (facing * CFrame.Angles(pitch, 0, 0)).LookVector
	camera.CFrame = CFrame.lookAt(focus - look * zoom, focus)
	camera.Focus = CFrame.new(focus)
end)

-- A small HUD: the game's name and the controls, in Rook's own font.
local hud = Instance.new("ScreenGui")
hud.Name = "RookHud"
hud.ResetOnSpawn = false
local title = Instance.new("TextLabel")
title.Name = "Title"
title.BackgroundColor3 = Color3.fromRGB(20, 20, 24)
title.BackgroundTransparency = 0.35
title.BorderSizePixel = 0
title.Position = UDim2.new(1, -312, 0, 12)
title.Size = UDim2.fromOffset(300, 58)
title.Font = Enum.Font.SourceSansBold
title.TextSize = 30
title.TextColor3 = Color3.fromRGB(255, 140, 60)
title.TextXAlignment = Enum.TextXAlignment.Left
title.Text = "  Rook"
title.Parent = hud
local help = Instance.new("TextLabel")
help.Name = "Help"
help.BackgroundTransparency = 1
help.Position = UDim2.new(0, 10, 0, 34)
help.Size = UDim2.new(1, -20, 0, 18)
help.Font = Enum.Font.SourceSans
help.TextSize = 15
help.TextColor3 = Color3.fromRGB(235, 235, 235)
help.TextXAlignment = Enum.TextXAlignment.Left
help.Text = "WASD walk · Space jump · right mouse turn"
help.Parent = title
hud.Parent = player:WaitForChild("PlayerGui")

-- The page's own chime (synthesized by the page, rbxasset://sounds/rook/),
-- on each jump.
local chime = Instance.new("Sound")
chime.Name = "Chime"
chime.SoundId = "rbxasset://sounds/rook/chime.wav"
chime.Volume = 0.6
chime.Parent = workspace
UserInputService.InputBegan:Connect(function(input, processed)
	if input.KeyCode == Enum.KeyCode.Space and not processed then
		chime:Play()
	end
end)

print("Rook web: LocalScript running. WASD to walk, Space to jump, right mouse or arrows to turn, wheel to zoom.")
