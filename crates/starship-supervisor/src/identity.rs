use anyhow::Result;
use std::{
    fs,
    os::unix::{
        fs::{chown, PermissionsExt},
        process::CommandExt,
    },
    path::Path,
    process::Command,
};

pub const USERLAND: u32 = 10001;
pub const CLUSTER_VEHICLED: u32 = 10002;
pub const CLUSTER_UI: u32 = 10003;
pub const DISPLAY: u32 = 10004;
pub const INFOTAINMENT_VEHICLED: u32 = 10005;
pub const VEHICLE_CLIENTS: u32 = 10006;

pub fn launch(command: &mut Command, uid: u32, gid: u32) {
    command.uid(uid).gid(gid);
}

pub fn applet_gid(uid: u32) -> u32 {
    if uid == CLUSTER_UI {
        VEHICLE_CLIENTS
    } else {
        uid
    }
}

pub fn directory(path: &Path, uid: u32, gid: u32, mode: u32) -> Result<()> {
    fs::create_dir(path)?;
    chown(path, Some(uid), Some(gid))?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

pub fn restrict_socket(path: &Path, applet_uid: Option<u32>) -> Result<()> {
    let (gid, mode) = applet_uid.map_or((0, 0o600), |uid| (applet_gid(uid), 0o660));
    chown(path, Some(0), Some(gid))?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}
