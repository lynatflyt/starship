.PHONY: all cluster protostar infotainment both headless containers build check clean

all: cluster

cluster:
	./scripts/start-starship.sh cluster

protostar:
	./scripts/start-starship.sh cluster --protostar

infotainment:
	./scripts/start-starship.sh infotainment

both:
	./scripts/start-starship.sh both

headless:
	./scripts/start-starship.sh --headless

containers:
	docker compose up --build --wait

build:
	cargo build --locked

check:
	cargo check --locked --workspace

clean:
	cargo clean
