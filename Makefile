.PHONY: run run-wsl build-win run-win test e2e e2e-win check clippy build setup-hooks

# WSL 環境なら Linux 版ではなく Windows 版を起動する（明示的に Linux 版を使う場合は run-wsl）
run:
ifdef WSL_DISTRO_NAME
	$(MAKE) run-win
else
	cargo run --bin conductty
endif

run-wsl:
	WAYLAND_DISPLAY="" WGPU_BACKEND=gl LIBGL_ALWAYS_SOFTWARE=1 cargo run --bin conductty

build-win:
	cargo build --target x86_64-pc-windows-gnu --bin conductty --bin conductty-server
	if [ -f ../conductty-plugins/Cargo.toml ]; then \
		cargo build --manifest-path ../conductty-plugins/Cargo.toml --target x86_64-pc-windows-gnu --bin conductty-plugin-github --bin conductty-plugin-docs && \
		cp -f ../conductty-plugins/target/x86_64-pc-windows-gnu/debug/conductty-plugin-github.exe ../conductty-plugins/target/x86_64-pc-windows-gnu/debug/conductty-plugin-docs.exe target/x86_64-pc-windows-gnu/debug/ ; \
	fi
	cp -f "$$(ls -t target/x86_64-pc-windows-gnu/debug/build/webview2-com-sys-*/out/x64/WebView2Loader.dll | head -n 1)" target/x86_64-pc-windows-gnu/debug/

run-win: build-win
	./target/x86_64-pc-windows-gnu/debug/conductty.exe

test:
	cargo test --workspace

e2e:
ifdef WSL_DISTRO_NAME
	$(MAKE) e2e-win
else
	cargo build -p term-mux --bin conductty-server
	cargo test -p term-app --test e2e_app -- --ignored --nocapture
endif

e2e-win: build-win
	cargo test --target x86_64-pc-windows-gnu -p term-app --test e2e_app --no-run
	exe="$$(ls -t target/x86_64-pc-windows-gnu/debug/build/term-app/*/out/e2e_app-*.exe target/x86_64-pc-windows-gnu/debug/deps/e2e_app-*.exe 2>/dev/null | head -n 1)"; \
	cp -f target/x86_64-pc-windows-gnu/debug/WebView2Loader.dll "$$(dirname "$$exe")/"; \
	CONDUCTTY_E2E_BIN="$$(wslpath -w "$$(pwd)/target/x86_64-pc-windows-gnu/debug/conductty.exe")" \
	WSLENV="$${WSLENV:+$${WSLENV}:}CONDUCTTY_E2E_BIN" \
	bash -o pipefail -c '"$$1" --ignored --nocapture < /dev/null 2>&1 | cat' _ "$$exe"

check:
	cargo check --workspace

clippy:
	cargo clippy --workspace

build:
	cargo build --release --bin conductty --bin conductty-server

setup-hooks:
	lefthook install
