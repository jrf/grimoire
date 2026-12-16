set shell := ["bash", "-uc"]

default:
    @just --list

build:
    cargo build

release:
    cargo build --release

run *args:
    cargo run -- {{ args }}

check:
    cargo clippy
    cargo fmt --check

check-all:
    ./scripts/check-all

fmt:
    cargo fmt

clean:
    cargo clean

# Render the extension icons from extension/icons/src/*.svg (needs rsvg-convert)
icons:
    cd extension/icons && for size in 48 128; do rsvg-convert -w $size -h $size src/icon.svg -o icon-$size.png; done
    cd extension/icons && for size in 16 32; do rsvg-convert -w $size -h $size src/icon-small.svg -o icon-$size.png; done

install:
    cargo install --path . --locked --force
    @if [ "$(uname)" = "Darwin" ]; then codesign -s - ~/.cargo/bin/grimoire; fi
    @echo "Installed → ~/.cargo/bin/grimoire"
