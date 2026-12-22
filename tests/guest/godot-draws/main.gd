# Usage: Godot --path godot-draws --rendering-driver d3d12 --disable-vsync
#        -- [cubes=8000] [frames=1500] [warmup=200] [shadows=1]
# Prints, after `frames` frames past `warmup`: average frames/s, median and
# 99th percentile frame times, and Godot's median CPU and GPU render times.
extends Node3D

var cubes := 8000
var frames := 1500
var warmup := 200
var shadows := true
var cam: Camera3D
var times: PackedFloat64Array = []
var cpu: PackedFloat64Array = []
var gpu: PackedFloat64Array = []
var last := 0
var n := 0

func _ready() -> void:
	for a in OS.get_cmdline_user_args():
		var kv := a.split("=")
		if kv.size() != 2:
			continue
		match kv[0]:
			"cubes": cubes = int(kv[1])
			"frames": frames = int(kv[1])
			"warmup": warmup = int(kv[1])
			"shadows": shadows = kv[1] != "0"
	var mesh := BoxMesh.new()
	mesh.size = Vector3(0.6, 0.6, 0.6)
	var side := int(ceil(pow(cubes, 1.0 / 3.0)))
	var rng := RandomNumberGenerator.new()
	rng.seed = 1
	var made := 0
	for x in side:
		for y in side:
			for z in side:
				if made == cubes:
					break
				var m := MeshInstance3D.new()
				m.mesh = mesh
				var mat := StandardMaterial3D.new()
				mat.albedo_color = Color(rng.randf(), rng.randf(), rng.randf())
				m.material_override = mat
				m.position = Vector3(x - side / 2.0, y - side / 2.0, z - side / 2.0) * 1.5
				add_child(m)
				made += 1
	var sun := DirectionalLight3D.new()
	sun.rotation_degrees = Vector3(-50, 30, 0)
	sun.shadow_enabled = shadows
	add_child(sun)
	cam = Camera3D.new()
	add_child(cam)
	RenderingServer.viewport_set_measure_render_time(get_viewport().get_viewport_rid(), true)
	print("lyon-draws: %d cubes, %d frames after %d, shadows %s" % [made, frames, warmup, shadows])

func _process(_delta: float) -> void:
	var t := Engine.get_process_frames() * 0.01
	var r := 1.5 * pow(cubes, 1.0 / 3.0) * 1.3
	cam.position = Vector3(sin(t) * r, r * 0.4, cos(t) * r)
	cam.look_at(Vector3.ZERO)
	var now := Time.get_ticks_usec()
	n += 1
	if n > warmup:
		times.append((now - last) / 1000.0)
		var vp := get_viewport().get_viewport_rid()
		cpu.append(RenderingServer.viewport_get_measured_render_time_cpu(vp) +
				RenderingServer.get_frame_setup_time_cpu())
		gpu.append(RenderingServer.viewport_get_measured_render_time_gpu(vp))
	last = now
	if times.size() >= frames:
		var total := 0.0
		for v in times:
			total += v
		times.sort()
		cpu.sort()
		gpu.sort()
		print("lyon-draws: %.1f fps, frame median %.2f ms, p99 %.2f ms, render cpu median %.2f ms, gpu median %.2f ms" % [
			1000.0 * times.size() / total, times[times.size() / 2],
			times[int(times.size() * 0.99)], cpu[cpu.size() / 2], gpu[gpu.size() / 2]])
		get_tree().quit()
