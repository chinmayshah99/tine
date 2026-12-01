#!/usr/bin/env bash
# Regenerates the fixture repos with the real tools so lockfiles are genuine.
# Fixtures are dependency-free so contract tests run offline. Run from anywhere.
set -euo pipefail
cd "$(dirname "$0")"
rm -rf py-uv py-pip js-npm js-pnpm-next go-mod swift-spm mixed-monorepo conflict

mkdir py-uv && (cd py-uv && uv init -q --name pyuv --no-workspace --vcs none . && uv lock -q && rm -f hello.py && echo 'print("uv ok")' > main.py)
mkdir py-pip && (cd py-pip && echo '# no deps' > requirements.txt && echo 'print("pip ok")' > main.py)
mkdir js-npm && (cd js-npm && echo '{"name":"jsnpm","version":"1.0.0","private":true}' > package.json && npm install -s --no-fund --no-audit && rm -rf node_modules)
mkdir -p js-pnpm-next/apps/web js-pnpm-next/packages/lib && (cd js-pnpm-next &&
  echo '{"name":"root","private":true}' > package.json &&
  printf 'packages:\n  - "apps/*"\n  - "packages/*"\n' > pnpm-workspace.yaml &&
  echo '{"name":"lib","version":"1.0.0","main":"index.js"}' > packages/lib/package.json &&
  echo 'module.exports = 42' > packages/lib/index.js &&
  echo '{"name":"web","private":true,"dependencies":{"lib":"workspace:*"}}' > apps/web/package.json &&
  echo 'module.exports = {}' > apps/web/next.config.js &&
  pnpm install -s && rm -rf node_modules apps/web/node_modules packages/lib/node_modules)
mkdir go-mod && (cd go-mod && go mod init example.com/gomod >/dev/null 2>&1 && printf 'package main\n\nfunc main() { println("go ok") }\n' > main.go)
mkdir -p swift-spm/Sources/Demo && (cd swift-spm &&
  printf '// swift-tools-version:5.9\nimport PackageDescription\n\nlet package = Package(\n    name: "Demo",\n    targets: [.executableTarget(name: "Demo")]\n)\n' > Package.swift &&
  echo 'print("hello")' > Sources/Demo/main.swift && printf '.build/\n' > .gitignore)
mkdir -p mixed-monorepo && cp -R go-mod mixed-monorepo/api && cp -R py-uv mixed-monorepo/ml && cp -R js-npm mixed-monorepo/web
mkdir conflict && (cd conflict && echo '{"name":"c","private":true}' > package.json && echo '{}' > package-lock.json && touch pnpm-lock.yaml)
for d in */; do printf 'node_modules\n.venv\n__pycache__\n' > "$d/.gitignore"; done
echo "fixtures regenerated"
