"""Cuts drive tiles and mascots out of the supplied sheets.

The drive sheet has real alpha. The mascot and app sheets do not: their
background is a grey pattern, which we key out via saturation/brightness,
keeping the largest connected area and eroding the edge slightly - good
enough for 44-96 px in the UI.
"""
from PIL import Image, ImageDraw, ImageFilter
import os
import collections

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
SRC = os.path.join(ROOT, "assets", "source")
UI = os.path.join(ROOT, "app", "ui", "assets")
ICONS = os.path.join(ROOT, "app", "src-tauri", "icons")
os.makedirs(UI, exist_ok=True)


def alpha_of(im, s_max=48, v_max=212, erode=5, keep_largest=True):
    w, h = im.size
    hsv = im.convert("HSV")
    S = hsv.getchannel("S").load()
    V = hsv.getchannel("V").load()
    mask = Image.new("L", (w, h), 0)
    mp = mask.load()
    for y in range(h):
        for x in range(w):
            if not (S[x, y] < s_max and V[x, y] < v_max):
                mp[x, y] = 255
    if keep_largest:
        seen = [[False] * h for _ in range(w)]
        best = []
        for y in range(h):
            for x in range(w):
                if mp[x, y] and not seen[x][y]:
                    q = collections.deque([(x, y)])
                    seen[x][y] = True
                    comp = []
                    while q:
                        cx, cy = q.popleft()
                        comp.append((cx, cy))
                        for nx, ny in ((cx + 1, cy), (cx - 1, cy), (cx, cy + 1), (cx, cy - 1)):
                            if 0 <= nx < w and 0 <= ny < h and mp[nx, ny] and not seen[nx][ny]:
                                seen[nx][ny] = True
                                q.append((nx, ny))
                    if len(comp) > len(best):
                        best = comp
        mask = Image.new("L", (w, h), 0)
        mp = mask.load()
        for x, y in best:
            mp[x, y] = 255
    mask = mask.filter(ImageFilter.MinFilter(erode)).filter(ImageFilter.GaussianBlur(0.6))
    return mask.point(lambda p: 255 if p > 110 else 0)


def cut(im, pad=0):
    a = im.getchannel("A") if im.mode == "RGBA" else alpha_of(im)
    bb = a.getbbox()
    if not bb:
        return None
    x0, y0, x1, y1 = bb
    x0, y0 = max(0, x0 - pad), max(0, y0 - pad)
    x1, y1 = min(im.size[0], x1 + pad), min(im.size[1], y1 + pad)
    out = im.crop((x0, y0, x1, y1)).convert("RGBA")
    out.putalpha(a.crop((x0, y0, x1, y1)))
    return out


def rounded_alpha(img, ratio=0.24, inset=0):
    m = Image.new("L", img.size, 0)
    ImageDraw.Draw(m).rounded_rectangle(
        [inset, inset, img.size[0] - 1 - inset, img.size[1] - 1 - inset],
        radius=int(min(img.size) * ratio),
        fill=255,
    )
    img.putalpha(Image.composite(img.getchannel("A"), Image.new("L", img.size, 0), m))
    return img


# ---------------- Drive tiles ----------------
sheet = Image.open(os.path.join(SRC, "iconset-drives.png")).convert("RGBA")
letters = "ABCDEFGHIJKLMNOPQRSTUVWX"


def runs(flags, minlen=40):
    out, start = [], None
    for i, on in enumerate(flags + [False]):
        if on and start is None:
            start = i
        if not on and start is not None:
            if i - start >= minlen:
                out.append((start, i))
            start = None
    return out


# The sheet has real alpha: find columns/rows via gaps in the alpha (the grid is uneven)
solid = sheet.getchannel("A").point(lambda v: 255 if v > 128 else 0)
W, H = solid.size
cols = runs([solid.crop((x, 0, x + 1, H)).getbbox() is not None for x in range(W)])
rows = runs([solid.crop((0, y, W, y + 1)).getbbox() is not None for y in range(H)])
assert len(cols) == 6 and len(rows) == 4, (cols, rows)
side = max(max(c1 - c0 for c0, c1 in cols), max(r1 - r0 for r0, r1 in rows))
for i, letter in enumerate(letters):
    (x0, x1), (y0, y1) = cols[i % 6], rows[i // 6]
    t = sheet.crop((x0, y0, x1, y1))
    sq = Image.new("RGBA", (side, side), (0, 0, 0, 0))
    sq.paste(t, ((side - t.width) // 2, (side - t.height) // 2))
    sq.resize((160, 160), Image.LANCZOS).save(os.path.join(UI, f"drive-{letter}.png"))

# Y: and Z: come as a separate two-icon sheet (also with real alpha)
yz = Image.open(os.path.join(SRC, "iconset-yz.png")).convert("RGBA")
for letter, half in (("Y", yz.crop((0, 0, yz.width // 2, yz.height))), ("Z", yz.crop((yz.width // 2, 0, yz.width, yz.height)))):
    box = half.getchannel("A").point(lambda v: 255 if v > 128 else 0).getbbox()
    t = half.crop(box)
    edge = int(max(t.size) * 1.16)  # extra margin so the tile is as large as in the A-X sheet
    sq = Image.new("RGBA", (edge, edge), (0, 0, 0, 0))
    sq.paste(t, ((edge - t.width) // 2, (edge - t.height) // 2))
    sq.resize((160, 160), Image.LANCZOS).save(os.path.join(UI, f"drive-{letter}.png"))

# ---------------- App-Icon ----------------
# The sheet has real alpha. Keep the biggest connected shape (cat head + sparkle),
# no rounded mask: it would clip the ears. (Cutting the sparkle out by colour
# bites into the cat, so it stays.)
app_sheet = Image.open(os.path.join(SRC, "iconset-app.png")).convert("RGBA")
region = app_sheet.crop((350, 40, 700, 350))
solid = region.getchannel("A").point(lambda v: 255 if v > 128 else 0)
small = solid.resize((region.width // 2, region.height // 2), Image.NEAREST).load()
sw, sh = region.width // 2, region.height // 2
seen, best = set(), []
for y0 in range(sh):
    for x0 in range(sw):
        if small[x0, y0] and (x0, y0) not in seen:
            q, comp = collections.deque([(x0, y0)]), []
            seen.add((x0, y0))
            while q:
                cx, cy = q.popleft()
                comp.append((cx, cy))
                for nx, ny in ((cx + 1, cy), (cx - 1, cy), (cx, cy + 1), (cx, cy - 1)):
                    if 0 <= nx < sw and 0 <= ny < sh and small[nx, ny] and (nx, ny) not in seen:
                        seen.add((nx, ny))
                        q.append((nx, ny))
            if len(comp) > len(best):
                best = comp
keep = Image.new("L", region.size, 0)
kp = keep.load()
for x, y in best:
    for dx in (0, 1):
        for dy in (0, 1):
            kp[x * 2 + dx, y * 2 + dy] = 255
keep = keep.filter(ImageFilter.MaxFilter(9))  # grow a little so the soft outline edge is kept
region.putalpha(Image.composite(region.getchannel("A"), Image.new("L", region.size, 0), keep))
bbox = region.getchannel("A").point(lambda v: 255 if v > 8 else 0).getbbox()
body = region.crop(bbox)
edge = int(max(body.size) * 1.08)
icon = Image.new("RGBA", (edge, edge), (0, 0, 0, 0))
icon.paste(body, ((edge - body.width) // 2, (edge - body.height) // 2))
icon = icon.resize((512, 512), Image.LANCZOS)
icon.save(os.path.join(ICONS, "icon.png"))
icon.resize((128, 128), Image.LANCZOS).save(os.path.join(ICONS, "128x128.png"))
icon.resize((32, 32), Image.LANCZOS).save(os.path.join(ICONS, "32x32.png"))
icon.save(
    os.path.join(ICONS, "icon.ico"),
    sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)],
)

# ---------------- Mascots ----------------
mascot_sheet = Image.open(os.path.join(SRC, "iconset-mascot.png")).convert("RGB")
regions = {
    "mascot-header": (150, 40, 900, 1010),
    "mascot-sleepy": (20, 590, 260, 800),
    "mascot-happy": (760, 150, 1015, 380),
    "mascot-worried": (770, 560, 1015, 815),
}
for name, box in regions.items():
    part = mascot_sheet.crop(box)
    out = cut(part, pad=2)
    if out is None:
        print("empty:", name)
        continue
    out.thumbnail((420, 420), Image.LANCZOS)
    out.save(os.path.join(UI, f"{name}.png"))

# Contact sheet
preview = Image.new("RGBA", (6 * 152, 4 * 152 + 300), (240, 244, 255, 255))
for i, letter in enumerate(letters):
    p = os.path.join(UI, f"drive-{letter}.png")
    if os.path.exists(p):
        t = Image.open(p)
        preview.paste(t, ((i % 6) * 152 + 4, (i // 6) * 152 + 4), t)
y = 4 * 152 + 10
for name in regions:
    p = os.path.join(UI, f"{name}.png")
    if os.path.exists(p):
        t = Image.open(p)
        t.thumbnail((120, 120), Image.LANCZOS)
        preview.paste(t, (y % 860, y if y < 4 * 152 else 4 * 152 + 10), t)
        y += 140
preview.save(os.path.join(SRC, "_tiles-preview.png"))
print("done")
