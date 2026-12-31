#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
if [[ "$(uname -s)" != Darwin ]]; then echo '请在 Mac 上运行此脚本。'; exit 1; fi
for tool in cargo rustc node npm clang; do
  if ! command -v "$tool" >/dev/null; then
    echo "缺少 $tool，请按 README.md 安装开发工具。"
    exit 1
  fi
done
xcode-select -p >/dev/null
npm ci
cargo test --locked -p sync-core
clang -fobjc-arc -framework Foundation -framework Network src-tauri/macos/check_low_data.m -o src-tauri/macos/check_low_data
npm run tauri -- build --bundles app --config '{"bundle":{"resources":["macos/check_low_data"]}}'
app="$(cargo metadata --no-deps --format-version 1 | node -pe 'JSON.parse(require("fs").readFileSync(0,"utf8")).target_directory')/release/bundle/macos/WPS Drive Sync.app"
test -d "$app"
echo "构建完成 $app"
open -R "$app"
