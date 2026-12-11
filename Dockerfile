FROM rust:1.100.0-trixie AS build
RUN apt-get update && apt-get install -y --no-install-recommends \
    g++ pkg-config libwayland-dev libxkbcommon-dev libseccomp-dev \
    qt6-base-dev qt6-base-dev-tools qt6-declarative-dev \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --locked --release \
    -p starshipd -p starship-compositor -p starship-placeholder -p starship-vehicled -p starship-shell -p starship-api-examples

FROM debian:trixie-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends \
    weston libegl1 libgl1-mesa-dri libxkbcommon0 libseccomp2 fonts-dejavu-core \
    libqt6core6t64 libqt6gui6 libqt6qml6 libqt6quick6 \
    qml6-module-qtquick qml6-module-qtquick-window qt6-wayland \
    && rm -rf /var/lib/apt/lists/* \
    && install -d -m 0711 /run/starship \
    && install -d -m 0700 -o 10002 /run/starship-vehicle
ENV STARSHIP_RUNTIME_DIR=/run/starship STARSHIP_ISOLATE_USERS=1 HOME=/tmp
COPY --from=build /src/target/release/starshipd /src/target/release/starship-compositor /src/target/release/starship-placeholder /src/target/release/starship-vehicled /usr/local/bin/
COPY deploy/container/starship-container.sh /usr/local/bin/starship-container
RUN chmod 0755 /usr/local/bin/starship-container
USER 0:0
ENTRYPOINT ["/usr/local/bin/starship-container"]
HEALTHCHECK --interval=2s --timeout=1s --start-period=25s --retries=3 CMD test -f /run/starship/ready

FROM runtime AS cluster
COPY --from=build /src/target/release/starship-shell /usr/local/bin/
COPY config/cluster-vehicle-policy.json /etc/starship/vehicle-policy.json
ENV STARSHIP_VEHICLE_POLICY=/etc/starship/vehicle-policy.json
CMD ["cluster", "--headless"]

FROM runtime AS infotainment
COPY --from=build /src/target/release/starship-api-examples /src/target/release/starship-example-widget /usr/local/bin/
COPY crates/starship-api-examples/manifest.json /etc/starship/apps/org.starship.examples/manifest.json
CMD ["infotainment", "--headless"]
