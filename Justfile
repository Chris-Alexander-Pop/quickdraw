set shell := ["bash", "-euo", "pipefail", "-c"]

# Release binary. The wheel listens on /tmp/dialpad.sock.
run:
    cargo run --release

still path="/tmp/qd.png":
    cargo run --release -- --still {{path}}

test:
    cargo test
