.PHONY: all cluster infotainment both setup-dev-cluster setup-dev-infotainment local-cluster local-infotainment local-infotainment-iphone local-both local-both-iphone local-protostar local-both-protostar iphone-sim iphone-sim-headless protostar headless containers build check clean qemu qemu-sim qemu-push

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

local-infotainment-iphone:
	./scripts/start-starship.sh infotainment --iphone-sim

local-both:
	./scripts/start-starship.sh both

local-both-iphone:
	./scripts/start-starship.sh both --iphone-sim

local-protostar:
	./scripts/start-starship.sh cluster --protostar

local-both-protostar:
	./scripts/start-starship.sh both --protostar

iphone-sim:
	cargo run --locked -p iphone-sim

iphone-sim-headless:
	cargo run --locked -p iphone-sim -- serve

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
