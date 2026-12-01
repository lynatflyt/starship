# Starship API Examples (`starship-api-examples`)

Infotainment (`MainContent`) reference application demonstrating Starship's userland APIs, plus the companion sandboxed cluster widget binary (`starship-example-widget`).

## Included API Modules

1. **Cluster Widget API (`widget_ipc`)**
   - Connects to `STARSHIP_WIDGET_HOST_SOCKET` (or `$XDG_RUNTIME_DIR/widget-host.sock`).
   - Sends `HostRequest::OpenSession` with the SHA-256 digest and size of `starship-example-widget`.
   - Receives `data_fd` (`SOCK_SEQPACKET`) and `upload_fd` (`SOCK_STREAM`) via `SCM_RIGHTS`.
   - Uploads the widget ELF on cache miss, observes `UploadComplete` / `Loaded` / `Ready` / `Presented`, streams `DataChannel::NavData` updates, sends `DataChannel::Asset` payloads, manages `WidgetControlMsg::Heartbeat` keep-alives (with a pause toggle to exercise `DropReason::LeaseExpired`), and sends `HostRequest::CloseSession`.

2. **Vehicle Data API (`vehicle_ipc`)**
   - Connects to `STARSHIP_VEHICLE_LOCAL_SOCKET` (or `$XDG_RUNTIME_DIR/vehicle.sock`).
   - Demonstrates on-demand `Request::GetState` queries, live `Request::Subscribe` streaming, and `Request::Command` (`Action::SetCabinTemperature`), displaying policy-projected signals, freshness (`current` / `stale` / `null` / omitted), and authorization errors.

## Expanding with New APIs

1. Add a new module under `src/examples/<api_name>.rs`.
2. Add its state struct to `ApiExamplesSnapshot` and its command variant to `ExampleCommand` in `src/examples/mod.rs`.
3. Register its metadata entry in `ExamplesEngine::catalog()` so it appears in the QML sidebar automatically, and add its page view in `cpp/examples_window.cpp`.
