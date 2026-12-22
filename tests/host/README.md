# Host-side test tools

- `vmctl.py`: QMP and guest-agent helpers for scripts that drive a running
  lyon-ctl VM from the host (`tests/guest/pointer/jump.py`,
  `tests/guest/virtiofs/check.py`): input over QMP, files and commands
  through the guest agent, and commands in the logged-on user's session.
- `thread-sample/`: samples a process's threads' stacks (no perf, no gdb).
- `d3d12-pso/`: builds vkd3d-proton's cached compute pipelines.
- `fg-timeline/`: reads render-server trace logs (`NPT_TRACE_DIR`,
  `LYON_VK_TRACE_DIR`) of a frame-generation program: a slice of queue
  work (`slice.py`) and the median per-frame cycle (`cycle.py`).
