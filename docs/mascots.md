# Mascot graphics for MountNya

The UI has four image slots. While the files are missing they are simply
omitted — the cards still work, but look less cute.

Location: `app/ui/assets/`
Names: `mascot-header.png`, `mascot-happy.png`, `mascot-sleepy.png`,
`mascot-worried.png`

**Important:** transparent background (PNG with alpha), the same character in
all four images, no text in the image.

## Shared style (copy into every prompt)

> kawaii anime chibi girl, ~14 years old, short mint-blue bob hair with a small
> ahoge, big sparkling blue eyes, white and light-blue hoodie, large pastel
> headphones with glowing teal ear cups, soft pastel palette (mint, lavender,
> baby blue, pink), clean thick white outline, soft cel shading, sticker style,
> fully transparent background, PNG with alpha, no text, no watermark,
> centered, 1024x1024

## 1. `mascot-header.png` — greeting, top right

> [Style] … the girl waving with one hand and making a small peace sign with the
> other, cheerful open-mouth smile, tiny golden sparkles around her, three-quarter
> body, slightly turned to the left, 1024x1024, transparent background

## 2. `mascot-happy.png` — connected server

> [Style] … the girl giving a thumbs up, happy closed-eye smile, small golden
> sparkles, upper body, facing forward, 512x512, transparent background

## 3. `mascot-sleepy.png` — disconnected server

> [Style] … the girl sleeping curled up with a small "z z" above her head, calm
> peaceful face, upper body, 512x512, transparent background

## 4. `mascot-worried.png` — error / host unreachable

> [Style] … the girl looking worried with a sweat drop, holding a tangled network
> cable with a sad plug, slightly tilted head, 512x512, transparent background

## Optional: drive icons

The drive icons are cut from `assets/source/iconset-drives.png`, which has real
alpha. If you want to regenerate them individually:

> set of 26 rounded-square drive icons, letters A to Z with a colon, pastel
> gradient per letter, thick white border, tiny cute decoration per letter,
> sticker style, transparent background, one icon per image, 512x512

Important: **individual** images with alpha, not a contact sheet — otherwise
nothing can be cut out cleanly.
