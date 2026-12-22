# godot-draws

A Godot 4 project that is bound by the CPU's draw submission: `cubes`
separate meshes, each with its own material (nothing batched or
instanced), a shadow-casting light and an orbiting camera. For measuring
how the host replays a D3D12 program that records many commands a frame
(Neptune's ring thread and executor).

    Godot_v4.8-stable_win64_console.exe --path godot-draws --rendering-driver d3d12 ^
      --disable-vsync --resolution 1920x1000 -- cubes=8000 frames=1500

It prints one line at the end: average frames/s, median and 99th
percentile frame times, and Godot's median CPU and GPU render times.
