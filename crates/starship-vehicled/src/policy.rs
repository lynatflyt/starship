use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use starship_protocol::{
    protostar::Reading,
    vehicle_ipc::{Action, PropertyState, State},
    vehicle_signals::{parse_property_value, PropertyKey, PropertySelector, VehicleProperty},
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
                                signals: VehicleProperty::ALL
                                    .iter()
                                    .map(|property| property.name().to_owned())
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
                    PropertySelector::parse(name).is_some(),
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
    pub fn permits_signal(&self, name: &str) -> bool {
        if self.signals.contains(name) {
            return true;
        }
        let Some(key) = PropertyKey::parse_signal_name(name) else {
            return false;
        };
        self.permits_key(key)
    }

    pub fn permits_key(&self, key: PropertyKey) -> bool {
        self.signals.iter().any(|pattern| {
            PropertySelector::parse(pattern).is_some_and(|selector| selector.matches(key))
        })
    }

    fn permits_property(&self, zoned_name: &str, entry: &PropertyState) -> bool {
        if let Some(key) = entry.key() {
            return self.permits_key(key);
        }
        self.permits_signal(zoned_name)
    }

    pub fn project(&self, state: &State) -> State {
        State {
            cluster_connected: state.cluster_connected,
            adapter_connected: state.adapter_connected,
            source_ready: state.source_ready,
            adapter: state.adapter.clone().filter(|_| self.adapter_details),
            signals: state
                .signals
                .iter()
                .filter(|(name, _)| self.permits_signal(name))
                .map(|(name, reading)| (name.clone(), reading.clone()))
                .collect(),
            properties: state
                .properties
                .iter()
                .filter(|(name, entry)| self.permits_property(name, entry))
                .map(|(name, entry)| (name.clone(), entry.clone()))
                .collect(),
        }
    }

    pub fn import(&self, state: State) -> io::Result<State> {
        let any_signal_reading = state.signals.values().any(Option::is_some);
        let any_property_reading = state.properties.values().any(|p| p.reading.is_some());
        if !state.cluster_connected
            || ((!state.adapter_connected || !state.source_ready)
                && (any_signal_reading || any_property_reading))
            || (!state.adapter_connected
                && (state.source_ready
                    || !state.signals.is_empty()
                    || !state.properties.is_empty()))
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
                if PropertyKey::parse_signal_name(name)
                    .and_then(|key| parse_property_value(key.property, value))
                    .is_none()
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid vehicle feed reading",
                    ));
                }
            }
        }
        for (zoned_name, entry) in &state.properties {
            let Some(key) = entry.key() else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid vehicle property entry",
                ));
            };
            if !entry.is_valid_metadata() || key.zoned_name() != *zoned_name {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "inconsistent vehicle property metadata",
                ));
            }
            if let Some(Reading::Current(value)) = &entry.reading {
                if parse_property_value(key.property, value).is_none() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid vehicle property reading",
                    ));
                }
            }
        }
        Ok(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use starship_protocol::vehicle_signals::area;

    fn sample_state() -> State {
        let driver_key = PropertyKey::new(VehicleProperty::DoorPos, area::DOOR_ROW_1_LEFT);
        let pass_key = PropertyKey::new(VehicleProperty::DoorPos, area::DOOR_ROW_1_RIGHT);
        let speed_key = PropertyKey::global(VehicleProperty::PerfVehicleSpeed);
        State {
            cluster_connected: true,
            adapter_connected: true,
            source_ready: true,
            adapter: None,
            signals: BTreeMap::from([
                ("vehicle.speed".to_owned(), Some(Reading::Current(json!(60.0)))),
                ("doors.driver.ajar".to_owned(), Some(Reading::Current(json!(true)))),
                ("doors.ajar@row1_right".to_owned(), Some(Reading::Current(json!(false)))),
            ]),
            properties: BTreeMap::from([
                (
                    speed_key.zoned_name(),
                    PropertyState::from_key(speed_key, Some(Reading::Current(json!(60.0)))),
                ),
                (
                    driver_key.zoned_name(),
                    PropertyState::from_key(driver_key, Some(Reading::Current(json!(true)))),
                ),
                (
                    pass_key.zoned_name(),
                    PropertyState::from_key(pass_key, Some(Reading::Current(json!(false)))),
                ),
            ]),
        }
    }

    #[test]
    fn policy_supports_property_wide_and_area_scoped_grants() {
        let all_doors: ReadGrant =
            serde_json::from_value(json!({ "signals": ["doors.ajar"] })).unwrap();
        let projected = all_doors.project(&sample_state());
        assert_eq!(projected.signals.len(), 2);
        assert!(projected.signals.contains_key("doors.driver.ajar"));
        assert!(projected.signals.contains_key("doors.ajar@row1_right"));
        assert_eq!(projected.properties.len(), 2);

        let driver_only: ReadGrant =
            serde_json::from_value(json!({ "signals": ["doors.ajar@row1_left"] })).unwrap();
        let projected = driver_only.project(&sample_state());
        assert_eq!(projected.signals.len(), 1);
        assert!(projected.signals.contains_key("doors.driver.ajar"));
        assert_eq!(projected.properties.len(), 1);
        assert!(projected.properties.contains_key("doors.ajar@row1_left"));

        let legacy_driver: ReadGrant =
            serde_json::from_value(json!({ "signals": ["doors.driver.ajar"] })).unwrap();
        let projected = legacy_driver.project(&sample_state());
        assert_eq!(projected.signals.len(), 1);
        assert!(projected.signals.contains_key("doors.driver.ajar"));
        assert_eq!(projected.properties.len(), 1);
        assert!(projected.properties.contains_key("doors.ajar@row1_left"));
    }

    #[test]
    fn import_rejects_inconsistent_property_metadata_and_readings() {
        let grant: ReadGrant =
            serde_json::from_value(json!({ "signals": ["doors.ajar", "vehicle.speed"] })).unwrap();
        assert!(grant.import(sample_state()).is_ok());

        let mut bad_meta = sample_state();
        bad_meta
            .properties
            .get_mut("doors.ajar@row1_left")
            .unwrap()
            .access = "write".to_owned();
        assert!(grant.import(bad_meta).is_err());

        let mut bad_reading = sample_state();
        bad_reading
            .properties
            .get_mut("vehicle.speed")
            .unwrap()
            .reading = Some(Reading::Current(json!(-5.0)));
        assert!(grant.import(bad_reading).is_err());
    }
}
