"""Print a window of an NPT_TRACE_DIR log (<pid>-npt.log): queue
ExecuteCommandLists/Signal/Wait and event gate waits as the decode loop
read them and as they ran, and fence values as the guest got them.

  slice.py NPT_LOG START_US DURATION_US [queue=name,...] [fence=name,...]

START_US 0 starts in the middle of the log.  Object ids print in hex
unless named, e.g. 6=Qgame f5=Fpres.
"""
import sys
F = sys.argv[1]; t0 = int(sys.argv[2]); dur = int(sys.argv[3])
names = {'ff008a02': 'ECL', 'ff008a06': 'Signal', 'ff008a07': 'Wait',
         '00050003': 'GATE_WAIT', '00010002': 'RING_NOTIFY'}
qn = dict(a.split('=') for a in sys.argv[4].split(',')) if len(sys.argv) > 4 else {}
fn = dict(a.split('=') for a in sys.argv[5].split(',')) if len(sys.argv) > 5 else {}
lines = [l.split() for l in open(F)]
start = int(lines[len(lines)//2][0]) if t0 == 0 else t0
for f in lines:
    if len(f) < 3: continue
    t = int(f[0])
    if t < start or t > start + dur: continue
    who = f[1].split('/')[1]
    ev = f[2]
    if ev == 'NPT-FB':
        print(f"{(t-start)/1000:8.3f} {who:16s} FB      {fn.get(f[4], f[4])} = {f[5]}")
        continue
    typ = f[5]; nm = names.get(typ, typ)
    if nm == 'RING_NOTIFY': continue
    q = qn.get(f[8], f[8])
    a0 = f[10]; a1 = int(f[11], 16)
    extra = ''
    if nm in ('Signal', 'Wait'): extra = f"{fn.get(a0, a0)} {a1}"
    elif nm == 'ECL': extra = f"n={int(a0,16) & 0xffffffff}"
    elif nm == 'GATE_WAIT': extra = f"{fn.get(f[8], f[8])} {int(a0,16)}"; q=''
    took = f[-1] if f[-2] == 'took' else ''
    print(f"{(t-start)/1000:8.3f} {who:16s} {ev[4:]:5s} {q:6s} {nm:9s} {extra} {took}")
