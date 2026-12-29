import fs from "fs";
import path from "path";

const root = process.cwd();

function copyDir(src, dst) {
  fs.mkdirSync(dst, { recursive: true });
  for (const entry of fs.readdirSync(src, { withFileTypes: true })) {
    const srcPath = path.join(src, entry.name);
    const dstPath = path.join(dst, entry.name);
    if (entry.isDirectory()) {
      copyDir(srcPath, dstPath);
    } else {
      fs.copyFileSync(srcPath, dstPath);
    }
  }
}

copyDir(path.join(root, "src", "renderer"), path.join(root, "dist", "renderer"));

const assetsDst = path.join(root, "dist", "assets");
fs.mkdirSync(assetsDst, { recursive: true });
const iconFiles = [
  "icon.png",
  "trayTemplate.png",
  "trayTemplate@2x.png",
  "tray-win.png",
  "tray-syncing.png",
  "tray-paused.png",
  "tray-error.png",
];
for (const name of iconFiles) {
  const src = path.join(root, "build", name);
  if (fs.existsSync(src)) {
    fs.copyFileSync(src, path.join(assetsDst, name));
  }
}
console.log("Copied renderer and icon assets to dist/.");
