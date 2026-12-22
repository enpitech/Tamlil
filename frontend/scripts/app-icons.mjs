// Regenerates every app icon from docs/tamlil/app-icon.svg.
//   cd frontend && node scripts/app-icons.mjs
// Renders the SVG with the bundled Chromium (transparent corners), runs
// `tauri icon` on it, and builds the macOS .icns from a variant where the tile
// is inset to 824/1024 (Apple's icon grid) so it is not oversized in the Dock.
// The in-app logo (public/logo-collapsed.png) comes from the same render.
import { createRequire } from 'module';
import { execFileSync } from 'child_process';
import fs from 'fs';
import os from 'os';
import path from 'path';

const require = createRequire(import.meta.url);
const { chromium } = require('playwright');
const root = path.resolve(path.dirname(new URL(import.meta.url).pathname), '..');
const svgPath = path.join(root, '..', 'docs', 'tamlil', 'app-icon.svg');
const iconsDir = path.join(root, 'src-tauri', 'icons');
const work = fs.mkdtempSync(path.join(os.tmpdir(), 'tamlil-icons-'));

const svg = fs.readFileSync(svgPath, 'utf8');
const inner = svg.split('>').slice(1).join('>').replace(/<\/svg>\s*$/, '');
const variants = {
  full: svg,
  mac: `<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024"><g transform="translate(100 100) scale(0.8046875)">${inner}</g></svg>`,
};

const browser = await chromium.launch();
for (const [name, markup] of Object.entries(variants)) {
  const page = await browser.newPage({ viewport: { width: 1024, height: 1024 }, deviceScaleFactor: 1 });
  await page.setContent(`<html><body style="margin:0;background:transparent">${markup}</body></html>`);
  await page.screenshot({ path: path.join(work, `${name}.png`), omitBackground: true, clip: { x: 0, y: 0, width: 1024, height: 1024 } });
  await page.close();
}
await browser.close();

const tauri = path.join(root, 'node_modules', '.bin', 'tauri');
for (const name of ['full', 'mac']) {
  execFileSync(tauri, ['icon', path.join(work, `${name}.png`), '-o', path.join(work, name)], { stdio: 'inherit' });
}
for (const file of fs.readdirSync(path.join(work, 'full'))) {
  if (file.endsWith('.png')) fs.copyFileSync(path.join(work, 'full', file), path.join(iconsDir, file));
}
for (const name of ['icon.ico', 'app_icon.ico']) fs.copyFileSync(path.join(work, 'full', 'icon.ico'), path.join(iconsDir, name));
for (const name of ['icon.icns', 'app_icon.icns']) fs.copyFileSync(path.join(work, 'mac', 'icon.icns'), path.join(iconsDir, name));

// Legacy sizes (not produced by `tauri icon`) and the in-app logo, resized from the full render
const page = await (await chromium.launch()).newPage();
const fullPng = fs.readFileSync(path.join(work, 'full.png')).toString('base64');
const resize = async (size) => {
  await page.setContent(`<canvas id="c" width="${size}" height="${size}"></canvas>`);
  return page.evaluate(async ({ src, size }) => {
    const img = new Image();
    img.src = `data:image/png;base64,${src}`;
    await img.decode();
    const c = document.getElementById('c');
    const ctx = c.getContext('2d');
    ctx.imageSmoothingQuality = 'high';
    ctx.drawImage(img, 0, 0, size, size);
    return c.toDataURL('image/png').split(',')[1];
  }, { src: fullPng, size });
};
const legacy = { 'icon_16x16.png': 16, 'icon_16x16@2x.png': 32, 'icon_32x32.png': 32, 'icon_32x32@2x.png': 64, 'icon_128x128.png': 128, 'icon_128x128@2x.png': 256, 'icon_256x256.png': 256, 'icon_256x256@2x.png': 512 };
for (const [name, size] of Object.entries(legacy)) fs.writeFileSync(path.join(iconsDir, name), Buffer.from(await resize(size), 'base64'));
fs.writeFileSync(path.join(root, 'public', 'logo-collapsed.png'), Buffer.from(await resize(500), 'base64'));
await page.context().browser().close();
console.log(`Icons written to ${iconsDir} and public/logo-collapsed.png (work dir ${work})`);
