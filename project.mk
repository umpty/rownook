UNCOVERED := crates.rownook.src.|crates.rownook-terminate.src.|crates.rownook-core.examples.|crates.rownook-core.src.(tunnel|workspace|catalog.(mysql|postgres)|export.postgres|wire.(auth|flow|mysql|postgres|target|tls))\.rs$$
SERVERS ?= mysql:8.4 mariadb:11.8 postgres:18

.PHONY: check-interface test-servers servers bundle bundle-linux bundle-macos bundle-windows

check: check-interface

check-interface: ui/node_modules
	$(MAKE) -C ui check

ui/node_modules: ui/package-lock.json
	cd ui && npm ci
	touch $@

ui/dist/index.html: ui/node_modules ui/index.html ui/package.json $(shell find ui/src -type f)
	cd ui && npx --no -- vite build
	touch $@

lint test build notices: ui/dist/index.html

servers:
	tools/servers start $(SERVERS)

test-servers: ui/dist/index.html
	test -s target/servers.env || tools/servers start $(SERVERS)
	. target/servers.env && export ROWNOOK_SERVERS && cargo llvm-cov --package rownook-core --locked --fail-under-lines $(COVERAGE) --ignore-filename-regex 'examples/' -- --include-ignored

VERSION ?= $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
MACHINE := $(shell uname -m | sed 's/arm64/aarch64/')

ifeq ($(OS),Windows_NT)
bundle: bundle-windows
else ifeq ($(shell uname -s),Darwin)
bundle: bundle-macos
else
bundle: bundle-linux
endif

bundle-linux: notices
	cargo build --release --locked --package rownook
	cd crates/rownook && ../../ui/node_modules/.bin/tauri bundle --bundles deb,appimage --config ../../packaging/bundle.json
	mkdir -p dist
	cp target/release/bundle/deb/*.deb dist/rownook-v$(VERSION)-linux-$(MACHINE).deb
	cp target/release/bundle/appimage/*.AppImage dist/rownook-v$(VERSION)-linux-$(MACHINE).AppImage

bundle-windows: notices
	cargo build --release --locked --package rownook
	cd crates/rownook && ../../ui/node_modules/.bin/tauri bundle --bundles nsis --config ../../packaging/bundle.json
	mkdir -p dist
	cp target/release/bundle/nsis/*-setup.exe dist/rownook-v$(VERSION)-windows-x86_64-setup.exe

MAC_TARGETS ?= aarch64-apple-darwin x86_64-apple-darwin

bundle-macos: contents := target/bundle/rownook.app/Contents
bundle-macos: notices
	for target in $(MAC_TARGETS); do rustup target add $$target && cargo build --release --locked --package rownook --target $$target || exit 1; done
	rm -rf target/bundle
	mkdir -p "$(contents)/MacOS" "$(contents)/Resources" dist
	lipo -create -output "$(contents)/MacOS/rownook" $(MAC_TARGETS:%=target/%/release/rownook)
	cp packaging/Info.plist "$(contents)/Info.plist"
	cp crates/rownook/icons/icon.icns LICENSE NOTICES ui/dist/licenses.md "$(contents)/Resources/"
	plutil -replace CFBundleShortVersionString -string "$(VERSION)" "$(contents)/Info.plist"
	plutil -replace CFBundleVersion -string "$(VERSION)" "$(contents)/Info.plist"
	plutil -lint "$(contents)/Info.plist"
	codesign --force --options runtime --sign - target/bundle/rownook.app
	codesign --verify --strict target/bundle/rownook.app
	ln -s /Applications target/bundle/Applications
	hdiutil create -quiet -ov -volname rownook -srcfolder target/bundle -format ULFO "dist/rownook-v$(VERSION)-macos-universal.dmg"
