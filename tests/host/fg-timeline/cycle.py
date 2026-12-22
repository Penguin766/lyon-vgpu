"""Per-frame cycle of a frame-generation D3D12 program, from one run's
NPT_TRACE_DIR log (<pid>-npt.log) and LYON_VK_TRACE_DIR log of the same
render server.

  cycle.py NPT_LOG VK_LOG GAME_QUEUE PRESENT_FENCE

GAME_QUEUE: the guest object id (hex, as the log prints it) of the queue
whose ExecuteCommandLists carries the frame (8 or more lists);
PRESENT_FENCE: the fence frame generation's last queue signals (find both
with slice.py).  Prints medians of: the cycle (game submit to game
submit), the game frame's GPU time, frame generation's GPU work after it,
the GPU idle before the next frame, the last PRESENT_FENCE publish to the
next frame's ExecuteCommandLists being read, and read to run.
"""
import sys, re, statistics as st
N, V = sys.argv[1], sys.argv[2]
GAMEQ = sys.argv[3] if len(sys.argv) > 3 else '6'
PRESF = sys.argv[4] if len(sys.argv) > 4 else 'f5'
# Neptune: game ECL (queue 6, n>=8) READ/RUN, Fpres FB times
reads, runs, fb = [], [], {}
for l in open(N):
    f = l.split()
    if len(f) < 6: continue
    t = int(f[0])
    if f[2] in ('NPT-READ', 'NPT-RUN') and f[5] == 'ff008a02' and f[8] == GAMEQ and (int(f[10], 16) & 0xffffffff) >= 8:
        (reads if f[2] == 'NPT-READ' else runs).append(t)
    elif f[2] == 'NPT-FB':
        fb.setdefault(f[4], []).append(t)
# Vulkan: submissions with many command buffers (the game frame) and completion of their signal
subs = []; done = {}
for l in open(V):
    f = l.split()
    if len(f) < 3: continue
    t = int(f[0])
    if f[2] == 'SUBMIT2':
        cb = int(re.search(r'cb (\d+)', l).group(1))
        s = l.split(' S ')[1].split()[0] if ' S ' in l else None
        subs.append((t, cb, s, f[4]))
    elif f[2] == 'HOST-WAIT':
        m = re.search(r'all (\w+:\d+)', l); d = int(f[-1].rstrip('us'))
        k = m.group(1)
        if k not in done or t + d < done[k]: done[k] = t + d
game = [(t, s) for t, cb, s, q in subs if cb >= 16]
allsub = sorted(subs)
pres = sorted(fb.get(PRESF, []))
def nxt(lst, t):
    for x in lst:
        if x >= t: return x
    return None
def prev(lst, t):
    p = None
    for x in lst:
        if x > t: break
        p = x
    return p
rows = []
for i, (ts, sig) in enumerate(game[:-1]):
    gdone = done.get(sig)
    if gdone is None: continue
    nts = game[i+1][0]
    # last Fpres publish before the next game READ
    r2 = prev(reads, nts); run2 = prev(runs, nts)
    if r2 is None or run2 is None or r2 < ts: continue
    pdone = prev(pres, r2)
    # GPU busy span after the game frame: last completion before next game submit
    lastdone = max([done[s] for t, cb, s, q in allsub if s in done and ts <= t < nts and done[s] <= nts] or [gdone])
    rows.append(dict(gpu_game=(gdone - ts)/1000, fg_after=(lastdone - gdone)/1000,
                     idle=(nts - lastdone)/1000, pres_to_read=(r2 - pdone)/1000 if pdone else None,
                     read_to_run=(run2 - r2)/1000, run_to_submit=(nts - run2)/1000, cycle=(nts - ts)/1000))
rows = rows[len(rows)//10:]
for k in ['cycle', 'gpu_game', 'fg_after', 'idle', 'pres_to_read', 'read_to_run', 'run_to_submit']:
    v = [r[k] for r in rows if r[k] is not None]
    v.sort()
    print(f"{k:14s} n={len(v):4d} median {st.median(v):6.2f} ms  p10 {v[len(v)//10]:6.2f}  p90 {v[9*len(v)//10]:6.2f}")
