.PHONY: all cluster infotainment both setup-dev-cluster setup-dev-infotainment local-cluster local-infotainment local-both local-protostar local-both-protostar protostar headless containers build check clean qemu qemu-sim qemu-push

all: cluster

cluster:
	./scripts/run-qemu.sh cluster

infotainment:
	./scripts/run-qemu.sh infotainment

both:
	./scripts/run-qemu.sh both

setup-dev-cluster:
	./scripts/setup-qemu-dev.sh cluster

setup-dev-infotainment:
	./scripts/setup-qemu-dev.sh infotainment

local-cluster:
	./scripts/start-starship.sh cluster

local-infotainment:
	./scripts/start-starship.sh infotainment

local-both:
	./scripts/start-starship.sh both

local-protostar:
	./scripts/start-starship.sh cluster --protostar

local-both-protostar:
	./scripts/start-starship.sh both --protostar

protostar: qemu-sim

headless:
	./scripts/start-starship.sh --headless

containers:
	docker compose up --build --wait

qemu:
	./scripts/run-qemu.sh cluster

qemu-sim:
	cargo run --locked -p protostar-bench -- --connect-socket .protostar/qemu/protostar.sock

qemu-push:
	./scripts/push-bin.sh $(BIN) $(PROFILE)

build:
	cargo build --locked

check:
	cargo check --locked --workspace

clean:
	cargo clean
