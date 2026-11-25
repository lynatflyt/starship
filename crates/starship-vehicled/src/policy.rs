use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use starship_protocol::{
    protostar::Reading,
    vehicle_ipc::{Action, State},
    vehicle_signals::VehicleSignal,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs, io,
};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    pub adapter_profile: Option<String>,
    pub local: BTreeMap<u32, Grant>,
    pub board: Option<Board>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Board {
    pub uid: u32,
    pub grant: Grant,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Grant {
    pub read: Option<ReadGrant>,
    commands: BTreeSet<CommandPermission>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReadGrant {
    signals: BTreeSet<String>,
    adapter_details: bool,
}

#[derive(Deserialize, Ord, PartialOrd, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum CommandPermission {
    SetCabinTemperature,
}

impl Policy {
    pub fn load(cluster: bool) -> Result<Self> {
        let bench = env::var_os("STARSHIP_VEHICLE_BENCH").as_deref() == Some("1".as_ref());
        let policy = match env::var_os("STARSHIP_VEHICLE_POLICY") {
            Some(path) => {
                ensure!(
                    !bench,
                    "bench vehicle access and a policy file are mutually exclusive"
                );
                let bytes =
                    fs::read(&path).with_context(|| format!("read vehicle policy {path:?}"))?;
                serde_json::from_slice::<Self>(&bytes).context("parse vehicle policy")?
            }
            None if bench && cluster => {
                // The supervisor and its built-in cluster applets share this
                // account on the bench.
                let uid = unsafe { libc::geteuid() };
                Self {
                    local: BTreeMap::from([(
                        uid,
                        Grant {
                            read: Some(ReadGrant {
                                signals: VehicleSignal::ALL
                                    .iter()
                                    .map(|signal| signal.name().to_owned())
                                    .collect(),
                                adapter_details: true,
                            }),
                            ..Grant::default()
                        },
                    )]),
                    ..Self::default()
                }
            }
            None if bench => bail!("bench vehicle access applies only to the cluster role"),
            None => Self::default(),
        };
        if let Some(board) = &policy.board {
            ensure!(
                !board
                    .grant
                    .read
                    .as_ref()
                    .is_some_and(|read| read.adapter_details),
                "adapter details are local to the cluster"
            );
        }
        for read in policy
            .local
            .values()
            .chain(policy.board.iter().map(|b| &b.grant))
            .filter_map(|grant| grant.read.as_ref())
        {
            for name in &read.signals {
                ensure!(
                    VehicleSignal::from_name(name).is_some(),
                    "unknown policy signal {name}"
                );
            }
        }
        Ok(policy)
    }
}

impl Grant {
    pub fn permits(&self, action: &Action) -> bool {
        match action {
            Action::SetCabinTemperature { .. } => self
                .commands
                .contains(&CommandPermission::SetCabinTemperature),
        }
    }
}

impl ReadGrant {
    pub fn project(&self, state: &State) -> State {
        State {
            cluster_connected: state.cluster_connected,
            adapter_connected: state.adapter_connected,
            source_ready: state.source_ready,
            adapter: state.adapter.clone().filter(|_| self.adapter_details),
            signals: state
                .signals
                .iter()
                .filter(|(name, _)| self.signals.contains(*name))
                .map(|(name, reading)| (name.clone(), reading.clone()))
                .collect(),
        }
    }

    pub fn import(&self, state: State) -> io::Result<State> {
        if !state.cluster_connected
            || ((!state.adapter_connected || !state.source_ready)
                && state.signals.values().any(Option::is_some))
            || (!state.adapter_connected && (state.source_ready || !state.signals.is_empty()))
            || state.adapter.is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "inconsistent vehicle feed state",
            ));
        }
        let state = self.project(&state);
        for (name, reading) in &state.signals {
            if let Some(Reading::Current(value)) = reading {
                if VehicleSignal::from_name(name)
                    .and_then(|signal| signal.parse_value(value))
                    .is_none()
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid vehicle feed reading",
                    ));
                }
            }
        }
        Ok(state)
    }
}
