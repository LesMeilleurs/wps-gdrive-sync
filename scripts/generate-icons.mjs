import fs from "fs";
import path from "path";
import zlib from "zlib";
import pngToIco from "png-to-ico";

const iconsDir = path.resolve(process.cwd(), "src-tauri", "icons");
fs.mkdirSync(iconsDir, { recursive: true });

// Minimal CRC32 + PNG encoder (pure JS, zero native bindings)
const crcTable = new Uint32Array(256);
for (let n = 0; n < 256; n++) {
  let c = n;
  for (let k = 0; k < 8; k++) {
    c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
  }
  crcTable[n] = c >>> 0;
}

function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    c = crcTable[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  }
  return (c ^ 0xffffffff) >>> 0;
}

function makeChunk(type, data) {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length, 0);
  const typeBuf = Buffer.from(type, "ascii");
  const crcBuf = Buffer.alloc(4);
  crcBuf.writeUInt32BE(crc32(Buffer.concat([typeBuf, data])), 0);
  return Buffer.concat([len, typeBuf, data, crcBuf]);
}

function encodePng(width, height, rgba) {
  const sig = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]);
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8;
  ihdr[9] = 6;
  ihdr[10] = 0;
  ihdr[11] = 0;
  ihdr[12] = 0;

  const stride = width * 4;
  const raw = Buffer.alloc((stride + 1) * height);
  for (let y = 0; y < height; y++) {
    const rowStart = y * (stride + 1);
    raw[rowStart] = 0;
    rgba.copy(raw, rowStart + 1, y * stride, (y + 1) * stride);
  }
  const idat = zlib.deflateSync(raw, { level: 9 });
  return Buffer.concat([
    sig,
    makeChunk("IHDR", ihdr),
    makeChunk("IDAT", idat),
    makeChunk("IEND", Buffer.alloc(0)),
  ]);
}

function encodeIcns(entries) {
  // Apple ICNS container wrapping PNG chunks (ic07=128, ic08=256, ic09=512, ic10=1024)
  const chunks = entries.map(({ type, data }) => {
    const header = Buffer.alloc(8);
    header.write(type, 0, 4, "ascii");
    header.writeUInt32BE(8 + data.length, 4);
    return Buffer.concat([header, data]);
  });
  const totalLen = 8 + chunks.reduce((sum, c) => sum + c.length, 0);
  const top = Buffer.alloc(8);
  top.write("icns", 0, 4, "ascii");
  top.writeUInt32BE(totalLen, 4);
  return Buffer.concat([top, ...chunks]);
}

function sdfRoundedRect(px, py, cx, cy, halfW, halfH, r) {
  const dx = Math.abs(px - cx) - (halfW - r);
  const dy = Math.abs(py - cy) - (halfH - r);
  const outside = Math.hypot(Math.max(dx, 0), Math.max(dy, 0));
  const inside = Math.min(Math.max(dx, dy), 0);
  return outside + inside - r;
}

function sdfSegment(px, py, x1, y1, x2, y2) {
  const vx = x2 - x1;
  const vy = y2 - y1;
  const wx = px - x1;
  const wy = py - y1;
  const len2 = vx * vx + vy * vy;
  const t = len2 === 0 ? 0 : Math.max(0, Math.min(1, (wx * vx + wy * vy) / len2));
  return Math.hypot(px - (x1 + t * vx), py - (y1 + t * vy));
}

function syncGlyphCoverage(nx, ny, strokeW, includeDoc = true) {
  const cx = 0.5;
  const cy = 0.5;
  const r = 0.27;
  const dx = nx - cx;
  const dy = ny - cy;
  const dist = Math.hypot(dx, dy);
  let angle = Math.atan2(dy, dx);
  if (angle < 0) angle += Math.PI * 2;
  const deg = (angle * 180) / Math.PI;
  const inTopArc = deg >= 205 && deg <= 345;
  const inBotArc = deg >= 25 && deg <= 165;

  let minD = 999;
  if (inTopArc || inBotArc) {
    minD = Math.min(minD, Math.abs(dist - r));
  }

  const a1 = (345 * Math.PI) / 180;
  const ax1 = cx + r * Math.cos(a1);
  const ay1 = cy + r * Math.sin(a1);
  minD = Math.min(minD, sdfSegment(nx, ny, ax1, ay1, ax1 - 0.08, ay1 - 0.06));
  minD = Math.min(minD, sdfSegment(nx, ny, ax1, ay1, ax1 + 0.045, ay1 - 0.09));

  const a2 = (165 * Math.PI) / 180;
  const ax2 = cx + r * Math.cos(a2);
  const ay2 = cy + r * Math.sin(a2);
  minD = Math.min(minD, sdfSegment(nx, ny, ax2, ay2, ax2 + 0.08, ay2 + 0.06));
  minD = Math.min(minD, sdfSegment(nx, ny, ax2, ay2, ax2 - 0.045, ay2 + 0.09));

  const arcDist = minD - strokeW * 0.5;
  if (!includeDoc) return arcDist;

  const docOuter = sdfRoundedRect(nx, ny, 0.5, 0.5, 0.095, 0.115, 0.025);
  const docOutline = Math.abs(docOuter) - strokeW * 0.28;
  const line1 = sdfSegment(nx, ny, 0.455, 0.47, 0.545, 0.47) - strokeW * 0.22;
  const line2 = sdfSegment(nx, ny, 0.455, 0.53, 0.525, 0.53) - strokeW * 0.22;

  return Math.min(arcDist, docOutline, line1, line2);
}

function blendPixel(buf, idx, r, g, b, a) {
  const alpha = Math.max(0, Math.min(1, a));
  const dstA = buf[idx + 3] / 255;
  const outA = alpha + dstA * (1 - alpha);
  if (outA <= 0) return;
  buf[idx] = Math.round((r * alpha + buf[idx] * dstA * (1 - alpha)) / outA);
  buf[idx + 1] = Math.round((g * alpha + buf[idx + 1] * dstA * (1 - alpha)) / outA);
  buf[idx + 2] = Math.round((b * alpha + buf[idx + 2] * dstA * (1 - alpha)) / outA);
  buf[idx + 3] = Math.round(outA * 255);
}

function renderAppIcon(size, colorStart, colorEnd) {
  const rgba = Buffer.alloc(size * size * 4);
  const aa = 1.5 / size;
  for (let y = 0; y < size; y++) {
    const ny = (y + 0.5) / size;
    for (let x = 0; x < size; x++) {
      const nx = (x + 0.5) / size;
      const idx = (y * size + x) * 4;

      const bgDist = sdfRoundedRect(nx, ny, 0.5, 0.5, 0.44, 0.44, 0.12);
      const bgAlpha = Math.max(0, Math.min(1, 0.5 - bgDist / aa));
      if (bgAlpha > 0) {
        const t = Math.max(0, Math.min(1, (nx + ny) * 0.5));
        const r = colorStart[0] + (colorEnd[0] - colorStart[0]) * t;
        const g = colorStart[1] + (colorEnd[1] - colorStart[1]) * t;
        const b = colorStart[2] + (colorEnd[2] - colorStart[2]) * t;
        blendPixel(rgba, idx, r, g, b, bgAlpha);
      }

      const gDist = syncGlyphCoverage(nx, ny, 0.068, size >= 48);
      const gAlpha = Math.max(0, Math.min(1, 0.5 - gDist / aa));
      if (gAlpha > 0) {
        blendPixel(rgba, idx, 255, 255, 255, gAlpha);
      }
    }
  }
  return encodePng(size, size, rgba);
}

function renderTemplateTrayIcon(size) {
  const rgba = Buffer.alloc(size * size * 4);
  const aa = 1.4 / size;
  for (let y = 0; y < size; y++) {
    const ny = (y + 0.5) / size;
    for (let x = 0; x < size; x++) {
      const nx = (x + 0.5) / size;
      const idx = (y * size + x) * 4;
      const gDist = syncGlyphCoverage(nx, ny, 0.1, false);
      const gAlpha = Math.max(0, Math.min(1, 0.5 - gDist / aa));
      if (gAlpha > 0) {
        blendPixel(rgba, idx, 0, 0, 0, gAlpha);
      }
    }
  }
  return encodePng(size, size, rgba);
}

async function main() {
  const blue = [37, 99, 235];
  const emerald = [16, 185, 129];
  const cyan = [14, 165, 233];
  const amber = [245, 158, 11];
  const red = [239, 68, 68];

  const icon32 = renderAppIcon(32, blue, emerald);
  const icon128 = renderAppIcon(128, blue, emerald);
  const icon256 = renderAppIcon(256, blue, emerald);
  const icon512 = renderAppIcon(512, blue, emerald);

  fs.writeFileSync(path.join(iconsDir, "32x32.png"), icon32);
  fs.writeFileSync(path.join(iconsDir, "128x128.png"), icon128);
  fs.writeFileSync(path.join(iconsDir, "128x128@2x.png"), icon256);
  fs.writeFileSync(path.join(iconsDir, "icon.png"), icon512);

  // macOS .icns
  const icnsBuf = encodeIcns([
    { type: "ic07", data: icon128 },
    { type: "ic08", data: icon256 },
    { type: "ic09", data: icon512 },
  ]);
  fs.writeFileSync(path.join(iconsDir, "icon.icns"), icnsBuf);

  // Windows .ico
  const icoBuffer = await pngToIco([icon256]);
  fs.writeFileSync(path.join(iconsDir, "icon.ico"), icoBuffer);

  // macOS menu bar Template icons + Windows state tray icons
  fs.writeFileSync(path.join(iconsDir, "trayTemplate.png"), renderTemplateTrayIcon(22));
  fs.writeFileSync(path.join(iconsDir, "trayTemplate@2x.png"), renderTemplateTrayIcon(44));
  fs.writeFileSync(path.join(iconsDir, "tray-win.png"), renderAppIcon(32, blue, emerald));
  fs.writeFileSync(path.join(iconsDir, "tray-syncing.png"), renderAppIcon(32, blue, cyan));
  fs.writeFileSync(path.join(iconsDir, "tray-paused.png"), renderAppIcon(32, amber, [217, 119, 6]));
  fs.writeFileSync(path.join(iconsDir, "tray-error.png"), renderAppIcon(32, red, [185, 28, 28]));

  console.log("Generated all Tauri v2 icons in src-tauri/icons/.");
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
