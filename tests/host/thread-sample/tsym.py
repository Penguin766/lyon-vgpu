"""Name the functions in tsample output.

  tsym.py MAPS SAMPLES                      leaf functions, most sampled first
  tsym.py MAPS SAMPLES FILTER               then, for the samples with a function
                                            whose name contains FILTER on the
                                            stack, their leaf functions and every
                                            function seen on their stacks
  tsym.py MAPS SAMPLES FILTER KEY [KEY...]  instead, those samples counted by the
                                            innermost KEY (a name substring) on
                                            their stacks, with their top leaves

MAPS is a copy of /proc/PID/maps taken while the process ran. Symbols come
from each library's own tables (nm, then nm -D); a stripped library shows as
lib+offset. Stack words can be stale, so a name seen on a stack is a strong
hint, not proof; the innermost KEY is usually the caller.
"""
import bisect
import collections
import subprocess
import sys


def load_maps(path):
    maps = []
    for line in open(path):
        f = line.split()
        if len(f) >= 6 and 'x' in f[1]:
            lo, hi = (int(x, 16) for x in f[0].split('-'))
            maps.append((lo, hi, int(f[2], 16), f[5]))
    return maps


_syms = {}


def symbols(path):
    if path in _syms:
        return _syms[path]
    bias = 0
    out = subprocess.run(['readelf', '-lW', path], capture_output=True, text=True).stdout
    for line in out.splitlines():
        f = line.split()
        if f and f[0] == 'LOAD' and 'E' in f[6:-1]:
            bias = int(f[2], 16) - int(f[1], 16)  # vaddr - file offset
            break
    tab = {}
    for flag in ([], ['-D']):
        out = subprocess.run(['nm', '-n', '--defined-only', '-S'] + flag + [path],
                             capture_output=True, text=True).stdout
        for line in out.splitlines():
            f = line.split()
            if len(f) == 4 and f[2] in 'tTwWiI':
                tab[int(f[0], 16)] = (int(f[1], 16), f[3])
    _syms[path] = (bias, sorted(tab), tab)
    return _syms[path]


def namer(maps):
    cache = {}

    def name(addr):
        if addr in cache:
            return cache[addr]
        r = f'{addr:#x}'
        for lo, hi, off, path in maps:
            if lo <= addr < hi:
                short = path.rsplit('/', 1)[-1]
                if path.startswith('['):
                    r = f'{short}+{addr - lo:#x}'
                    break
                bias, keys, tab = symbols(path)
                v = addr - lo + off + bias
                i = bisect.bisect_right(keys, v) - 1
                if i >= 0 and (tab[keys[i]][0] == 0 or v < keys[i] + tab[keys[i]][0] + 64):
                    r = f'{short}!{tab[keys[i]][1]}'
                else:
                    r = f'{short}+{v:#x}'
                break
        cache[addr] = r
        return r
    return name


def main():
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    name = namer(load_maps(sys.argv[1]))
    flt = sys.argv[3] if len(sys.argv) > 3 else None
    keys = sys.argv[4:]
    leaf, fleaf, fstack = collections.Counter(), collections.Counter(), collections.Counter()
    by_key = collections.Counter()
    key_leaf = collections.defaultdict(collections.Counter)
    total = matched = 0
    for line in open(sys.argv[2]):
        names = [name(int(x, 16)) for x in line.split()]
        if not names:
            continue
        total += 1
        leaf[names[0]] += 1
        if not flt or not any(flt in s for s in names):
            continue
        matched += 1
        if keys:
            hit = next((k for s in names for k in keys if k in s), 'other')
            by_key[hit] += 1
            key_leaf[hit][names[0]] += 1
        else:
            fleaf[names[0]] += 1
            fstack.update(set(names[1:]))
    pct = lambda n, d: f'{100 * n / max(d, 1):6.2f}%'
    print(f'{total} samples')
    for k, v in leaf.most_common(25):
        print(f'{pct(v, total)}  {k}')
    if not flt:
        return
    print(f'\n{matched} samples ({pct(matched, total).strip()}) with {flt} on the stack')
    if keys:
        for k, v in by_key.most_common():
            tops = ', '.join(f'{x} {y}' for x, y in key_leaf[k].most_common(3))
            print(f'{pct(v, matched)}  {k}:  {tops}')
        return
    print('leaf functions:')
    for k, v in fleaf.most_common(30):
        print(f'{pct(v, matched)}  {k}')
    print('functions on their stacks:')
    for k, v in fstack.most_common(40):
        print(f'{pct(v, matched)}  {k}')


if __name__ == '__main__':
    main()
