mod cluster;
mod ipc;
mod outbound;
mod policy;
mod protostar_source;
mod serial;
mod source;
mod vhal_source;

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
    let board_endpoint = env::var_os("STARSHIP_VEHICLE_BOARD_SOCKET")
        .as_deref()
        .map(ipc::Endpoint::parse)
        .transpose()?;
    ensure!(
        board_endpoint.is_some() == policy.board.is_some(),
        "vehicle board socket and board policy must be configured together"
    );
    ensure!(
        board_endpoint.as_ref() != Some(&ipc::Endpoint::Unix(local_path.clone())),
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
    let mut vehicle_source = if cluster {
        Some(source::from_env(policy.adapter_profile.as_deref())?)
    } else {
        None
    };
    let run_role = async {
        if cluster {
            let mut vehicle_source = vehicle_source.take().expect("cluster source configured");
            let serve_board = async {
                match board_endpoint.as_ref() {
                    Some(ep) => {
                        let board = ipc::Listener::bind_endpoint(ep, 0o660).await?;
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
                cluster::run_source(vehicle_source.as_mut(), &state, &mut commands)
            )?;
            Ok(())
        } else {
            match (board_endpoint.as_ref(), policy.board.as_ref()) {
                (Some(ep), Some(board)) => ipc::receive_feed(ep, board, &state).await,
                _ => std::future::pending().await,
            }
        }
    };
    let audience = if cluster {
        ipc::Audience::Local(queue.clone())
    } else {
        ipc::Audience::Relay(board_endpoint.clone())
    };
    tokio::select! {
        result = run_role => result,
        result = local.serve(updates.clone(), &policy, audience) => result,
        _ = terminate.recv() => Ok(()),
        result = tokio::signal::ctrl_c() => Ok(result?),
    }
}
