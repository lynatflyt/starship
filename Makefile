.PHONY: all full dev app build check clean

all: full

# Start the full environment
full:
	./scripts/start-starship.sh full

# Start only the daemons (for development)
dev:
	./scripts/start-starship.sh dev

# Run the app template (requires daemons running)
app:
	./scripts/start-starship.sh app

# Build everything
build:
	cargo build

# Check everything
check:
	cargo check

clean:
	cargo clean
