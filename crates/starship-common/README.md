# Starship Common (`starship-common`)

Shared types, constants, and error definitions used across the entire Starship codebase.

## Contents

- **Constants:** D-Bus service names, object paths, and UI layout constants.
- **Types:** Shared data structures like `VehicleData`, `MediaInfo`, `SystemStatus`, and `Rect`.
- **Errors:** Standard error types for the Starship ecosystem.

## Design Goals

This crate should remain "lean" with minimal dependencies to ensure fast compilation for all downstream crates.
