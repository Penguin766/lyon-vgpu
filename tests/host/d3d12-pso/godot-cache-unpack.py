# Extract the DXIL shaders and root signatures of Godot .d3d12.cache files.
# Usage: godot-cache-unpack.py OUT_DIR SHADER_NAME/HASH/FILE.d3d12.cache... (run from the cache dir)
# Pull every DXIL shader and root signature out of Godot's .d3d12.cache files,
# in file order, so each shader can be paired with the root signature after it.
import sys, os, struct
from compression import zstd
out = sys.argv[1]; os.makedirs(out, exist_ok=True)
MAGIC = b'\x28\xb5\x2f\xfd'
for path in sys.argv[2:]:
    name = path.split('/')[-3]; d = open(path, 'rb').read(); items = []
    i = 0
    while (j := d.find(MAGIC, i)) >= 0:
        dec = zstd.ZstdDecompressor()
        try:
            blob = dec.decompress(d[j:]); items.append((j, 'S', blob)); i = j + 4
        except Exception: i = j + 4
    i = 0
    while (j := d.find(b'DXBC', i)) >= 0:
        size = struct.unpack_from('<I', d, j + 24)[0]; items.append((j, 'R', d[j:j + size])); i = j + 4
    items.sort(key=lambda t: t[0])
    n = 0
    for off, t, blob in items:
        if t == 'S':
            assert blob[:4] == b'DXBC', (name, off, blob[:8])
            cnt = struct.unpack_from('<I', blob, 28)[0]
            offs = struct.unpack_from(f'<{cnt}I', blob, 32)
            parts = [blob[o:o+4] for o in offs]
            o = offs[parts.index(b'DXIL')]; ver = struct.unpack_from('<I', blob, o + 8)[0]
            kind = 'PVHGDCLMA'[(ver >> 16) & 0xf]
            fn = f'{out}/{name}.{n:03d}.{kind}.dxil'
        else:
            fn = f'{out}/{name}.{n:03d}.rs'
        open(fn, 'wb').write(blob); n += 1
