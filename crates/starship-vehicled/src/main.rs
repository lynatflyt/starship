mod cluster;
mod ipc;
mod outbound;
mod policy;
mod serial;

use anyhow::{bail, ensure, Context, Result};
use policy::Policy;
use starship_protocol::{
    protostar::Snapshot,
    vehicle_ipc::{State, LOCAL_SOCKET},
};
use std::{env, path::PathBuf, sync::Arc};
use tokio::{
    signal::unix::{signal, SignalKind},
    sync::watch,
};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let cluster = match env::args().nth(1).as_deref() {
        None | Some("cluster") => true,
        Some("infotainment") => false,
        _ => bail!("usage: starship-vehicled [cluster|infotainment]"),
    };
    ensure!(env::args_os().len() <= 2, "expected only the vehicled role");
    let policy = Arc::new(Policy::load(cluster)?);
    let runtime = env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is required")?;
    let local_path = env::var_os("STARSHIP_VEHICLE_LOCAL_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(runtime).join(LOCAL_SOCKET));
    let board_path = env::var_os("STARSHIP_VEHICLE_BOARD_SOCKET").map(PathBuf::from);
    ensure!(
        board_path.is_some() == policy.board.is_some(),
        "vehicle board socket and board policy must be configured together"
    );
    ensure!(
        board_path.as_ref() != Some(&local_path),
        "vehicle sockets must use different paths"
    );

    let group_only =
        env::var_os("STARSHIP_VEHICLE_LOCAL_GROUP_ONLY").as_deref() == Some("1".as_ref());
    let local = ipc::Listener::bind(&local_path, if group_only { 0o660 } else { 0o666 })?;
    let initial = if cluster {
        State::from(&Snapshot::default())
    } else {
        State::default()
    };
    let (state, updates) = watch::channel(initial);
    let (queue, mut commands) = outbound::channel();
    let mut terminate = signal(SignalKind::terminate())?;
    let run_role = async {
        if cluster {
            let endpoint = env::var_os("STARSHIP_PROTOSTAR_DEVICE").map(PathBuf::from);
            let serve_board = async {
                match board_path.as_deref() {
                    Some(path) => {
                        let board = ipc::Listener::bind(path, 0o666)?;
                        board
                            .serve(
                                updates.clone(),
                                &policy,
                                ipc::Audience::Board(queue.clone()),
                            )
                            .await
                    }
                    None => std::future::pending().await,
                }
            };
            tokio::try_join!(
                serve_board,
                cluster::run(
                    endpoint.as_deref(),
                    policy.adapter_profile.as_deref(),
                    &state,
                    &mut commands,
                )
            )?;
            Ok(())
        } else {
            match (board_path.as_deref(), policy.board.as_ref()) {
                (Some(path), Some(board)) => ipc::receive_feed(path, board, &state).await,
                _ => std::future::pending().await,
            }
        }
    };
    let audience = if cluster {
        ipc::Audience::Local(queue.clone())
    } else {
        ipc::Audience::Relay(board_path.clone())
    };
    tokio::select! {
        result = run_role => result,
        result = local.serve(updates.clone(), &policy, audience) => result,
        _ = terminate.recv() => Ok(()),
        result = tokio::signal::ctrl_c() => Ok(result?),
    }
}
