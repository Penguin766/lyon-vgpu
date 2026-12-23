# Mouse capture for games

- `recentre.cs`: a stand-in for a game that recentres the cursor
  (`SetCursorPos` to its window's middle each frame) and counts the motion
  it sees as camera yaw and pitch. `recentre.exe visible|hidden SECONDS LOG`.
- `watch.cs`: runs lyon-agent's detector (`guest/lyon-agent/lyon-agent.cs`)
  on its own and logs `recentre=` / `pulled=` as they change, with the state
  in `LOG.state` for a host to poll. `watch.exe SECONDS LOG [v]` (`v` adds
  every tablet report and the cursor).
- `jump.py`, run on the host against a running VM: builds both in the guest,
  measures the camera jump as capture starts (with and without `pulled`),
  and checks `pulled` against false alarms on the desktop. Prints PASS or
  FAILED.

      tests/guest/pointer/jump.py win11 [RUNS]

  It takes the foreground in Windows for about two minutes (RUNS=3), and
  puts up windows of its own, one of them run as administrator; it doesn't
  touch the host's pointer. Passing: `new` yaw ~420 with pitch 0, `old`
  several times that; no `pulled` from tablet motion, even or fast, with
  an ordinary or an administrator's window in front; `pulled=1` after
  `SetCursorPos`, `pulled=0` after relative motion. `AGENT=path` builds
  the detector from another copy of `lyon-agent.cs`, to compare.
