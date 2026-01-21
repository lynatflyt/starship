# Starship Protocol (`starship-protocol`)

This crate defines the D-Bus interfaces used for communication between different components of the Starship cluster.

## Protocols

### 1. `Vehicle1` (`com.starship.Vehicle1`)
Handles real-time vehicle telemetry data.
- **Source:** `starship-vehicled`
- **Properties:** Speed, RPM, Fuel Level, Coolant Temp, Engine Load, Battery Voltage.

### 2. `System1` (`com.starship.System1`)
Handles cluster state, configuration, and secrets.
- **Source:** `starship-systemd`
- **Methods:** `SetConfig`, `GetConfig`, `SetSecret`, `GetSecret`.
- **Properties:** Theme, DistanceUnit, TemperatureUnit.

## Usage

Add this crate as a dependency to use the generated D-Bus proxies:

```rust
use starship_protocol::SystemProxy;
// ... use the proxy to call methods or get properties
```
