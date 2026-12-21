# Starship Common (`starship-common`)

Shared applet roles, runtime marker paths, and compositor control helpers used by `starshipd` and `starship-compositor`:

- **`launch.rs`** — `AppletRole` (`StatusBar`, `QuickSettings`, `MainContent`, `ClusterWidget`) and runtime marker/socket constants (`READY_FILE`, `WIDGET_CTL_SOCKET`).
- **`widget_ctl.rs`** — `CompositorCtlCmd` (`AttachWidget`, `DetachWidget`, `AttachApp`, `SetActiveApp`, `DetachApp`, `SetAppPid`), `DecodedCtlCmd`, framing helpers, and `SCM_RIGHTS` FD-passing utilities.
