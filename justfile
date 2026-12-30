build:
    cargo build --release --locked --target-dir target

install: build
    install -Dm755 target/release/vantage "$HOME/.local/bin/vantage"

uninstall:
    rm -f -- "$HOME/.local/bin/vantage"
