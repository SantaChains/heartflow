#!/usr/bin/env bun
// gen-wordmark.mjs — turn any TTF/OTF into a text-as-outlines SVG wordmark.
//
// Usage:
//   bun scripts/gen-wordmark.mjs --font <url|path> --text Hiraeth \
//     --out image/README/hiraeth-logo.svg [--size 140] \
//     [--stops "#9db9f7,#7aa2f7,#3e5cae"] [--pad 16]
//
// Dependencies: bun + opentype.js (MIT). Install once next to the script:
//   cd scripts && bun add opentype.js
//
// Licensing: pass a SIL OFL font (Google Fonts repo hosts hundreds). OFL
// permits commercial use and conversion; its distribution obligations apply
// to the *font file* — if you commit the .ttf itself, ship the OFL text
// alongside. Outline paths converted into an SVG are not font software, so
// the generated wordmark carries no OFL obligation; crediting the typeface
// in the README is the courteous norm. Current wordmark of this repo:
// UnifrakturCook Bold (SIL OFL 1.1, google/fonts/ofl/unifrakturcook).

import * as opentype from "opentype.js";
import { writeFileSync, readFileSync } from "node:fs";

function arg(name, fallback) {
  const i = process.argv.indexOf(`--${name}`);
  return i > 0 ? process.argv[i + 1] : fallback;
}

const fontSrc = arg("font");
const text = arg("text");
const out = arg("out");
if (!fontSrc || !text || !out) {
  console.error("required: --font <url|path> --text <text> --out <svg>");
  process.exit(1);
}
const size = Number(arg("size", 140));
const pad = Number(arg("pad", 16));
const stops = (arg("stops", "#9db9f7,#7aa2f7,#3e5cae").split(",").concat("#000", "#000")).slice(0, 3);

const bytes = fontSrc.startsWith("http")
  ? new Uint8Array(await (await fetch(fontSrc)).arrayBuffer())
  : readFileSync(fontSrc);
const font = opentype.parse(bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength));

const raw = font.getPath(text, 0, 0, size);
const box = raw.getBoundingBox();
const w = Math.ceil(box.x2 - box.x1 + pad * 2);
const h = Math.ceil(box.y2 - box.y1 + pad * 2);
const d = font.getPath(text, -box.x1 + pad, -box.y1 + pad, size).toPathData(2);
const top = pad, bottom = pad + (box.y2 - box.y1);

const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}" role="img" aria-label="${text}">
  <defs>
    <linearGradient id="ink" x1="0" y1="${top}" x2="0" y2="${bottom}" gradientUnits="userSpaceOnUse">
      <stop offset="0" stop-color="${stops[0]}"/>
      <stop offset="0.55" stop-color="${stops[1]}"/>
      <stop offset="1" stop-color="${stops[2]}"/>
    </linearGradient>
  </defs>
  <path fill="url(#ink)" d="${d}"/>
</svg>
`;
writeFileSync(out, svg);
console.log(`${out}: ${w}x${h}`);
