# moms-day-cards 🌼

การ์ดวันแม่สามใบ — a little set of three swipeable Mother's Day cards, in Thai,
built to be opened on a phone. The middle card turns over to a framed photograph.

Pressed jasmine on cream paper, for 12 สิงหาคม.

## What it is

One `index.html` plus your photo. No build step, no dependencies, no external requests —
the flowers are inline SVG and the fonts are system fonts, so it loads instantly and works
offline. Open the file and it runs.

## Adding the photograph

Put the picture next to `index.html` and name it **`photo.jpg`**. Until you do, card 2
shows a dashed placeholder saying where the file belongs.

Prefer to keep everything in a single file you can send as one attachment? Base64 the
image and paste it into `CONFIG.photo` as a `data:` URI instead:

```sh
echo "data:image/jpeg;base64,$(base64 -w0 photo.jpg)"
```

The photo is cropped to 3:4 from the centre, biased slightly upward
(`object-position: center 30%`) so a face stays in frame.

- **Swipe** sideways for the next card (native CSS scroll-snap)
- **Tap** a card to turn it over
- Card 2 turns over to the photograph, mounted like a print
- Confetti on the first card
- Jasmine petals drifting in the background
- Jasmine corners are drawn as SVG — one cluster defined once, reused and
  rotated for the opposite corner — and the paper grain is generated with
  `feTurbulence`, so there are no image files at all

## Changing the words

Everything you'd want to edit is in one `CONFIG` and `CARDS` block near the top of the
`<script>` in `index.html`:

```js
const CONFIG = {
  from: "",                  // your name, to sign the last card
  photo: "photo.jpg",        // a filename, or a full data: URI
  photoCaption: "แม่ของผม"
};

const CARDS = [
  {
    front: { title: "สุขสันต์วันแม่ครับ", body: "ขอให้แม่มีความสุขมาก ๆ" },
    back:  { title: "", body: "การ์ดใบเล็ก ๆ ..." },
    burst: true              // this card fires the confetti
  },
  {
    front: { title: "Thank you", body: "ขอบคุณนะครับ<br>ที่เป็นแม่ของผม" },
    back:  { photo: true }   // this face shows the photograph
  },
  // ...
];
```

- `front` / `back` each take a `title`, a `body`, and optionally `sig: true` for the signature
- A face with `photo: true` shows the framed photograph instead of text, and drops the
  flower corners so nothing competes with it
- Use `<br>` to choose your own line breaks — Thai has no spaces between words, so
  browsers break it in awkward places if you leave it to them
- Add or remove entries and the dots, counters and swiping all adjust themselves

Signing off: leave `from` blank and the last card reads `ด้วยรัก จากลูก`; set it and
it becomes `ด้วยรัก, <name>`.

## Running it locally

```sh
python3 -m http.server 8000
# then open http://localhost:8000
```

Or just double-click `index.html`.

## Publishing

Pushing to `main` triggers `.github/workflows/pages.yml`, which publishes the site to
GitHub Pages at `https://phankrawee.github.io/moms-day-cards/`.

The workflow enables Pages itself on the first run, so there's nothing to switch on by hand.
If the first run fails, check **Settings → Actions → General → Workflow permissions** is set
to *Read and write permissions*.

## Built for phones

The things that usually break a page on a phone, handled:

- `100svh` rather than `100vh`, so nothing hides under the iOS Safari toolbar
- `env(safe-area-inset-*)` padding to clear the notch and home indicator
- Swiping is native CSS scroll-snap — no gesture library fighting the browser
- Every tap target is at least 44×44 px
- Tap to flip, never hover
- Canvas effects are DPR-aware, scale down on small screens, and pause when the tab is hidden
- `prefers-reduced-motion` turns the animation off and keeps the cards readable
- A swipe that starts on a card can't accidentally flip it — a tap only counts if
  the finger stayed within 10px and the track didn't scroll underneath it
- The track contains its overscroll, so a swipe never becomes the browser's
  back-navigation gesture
- Thai is set with generous line-height for tone marks and no letter-spacing
- Light only, by choice — a phone in dark mode still shows the jasmine design
- The page never scrolls sideways

Checked with Playwright on iPhone SE, iPhone 14 Pro, Pixel 7, a 320 px screen and
landscape, plus a dark-OS pass and reduced motion. The suite also asserts that the
card text never sits under the flower art, that the photograph loads and stays inside
its card, and that dragging across a card doesn't flip it — that last one fails if the
tap guard is removed.
