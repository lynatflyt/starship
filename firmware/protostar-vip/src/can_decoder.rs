//! CAN-to-VHAL decoder and ProtoStar 1.0 COBS + CRC-16 packet emitter.
//!
//! Translates raw 8-byte CAN frames (example DBC-style vehicle profile) into
//! [`protostar_types::vhal::VehicleProperty`] + [`AreaId`] observations and encodes
//! them via [`protostar_types::AdapterSession`] without heap allocation.

use protostar_types::{
    area, AdapterInfo, AdapterSession, DriverDoorAjar, DriverDoorLocked, Encoding, EngineRpm,
    Error, ManifestDef, ObservationValue, PropertyKey, SignalBinding, SignalDef, SignalKind,
    SourceStatus, VehicleGear, VehicleProperty, VehicleSpeed, WriteMode, MAX_PACKET,
};

/// Example DBC CAN IDs for the `vip.dbc.v1` vehicle profile.
pub const CAN_ID_POWERTRAIN: u32 = 0x100;
pub const CAN_ID_BODY_DOORS: u32 = 0x200;

/// Raw 8-byte CAN 2.0 / CAN-FD classic-compatible frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CanFrame {
    pub id: u32,
    pub is_extended: bool,
    pub dlc: u8,
    pub data: [u8; 8],
}

impl CanFrame {
    /// Construct an 11-bit standard CAN frame with 8-byte payload.
    pub const fn standard(id: u16, data: [u8; 8]) -> Self {
        Self {
            id: id as u32,
            is_extended: false,
            dlc: 8,
            data,
        }
    }
}

/// Safety-relevant discrete flags decoded from the body CAN frame (`0x200`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BodySafetyFlags {
    pub seatbelt_unbuckled: bool,
    pub driver_brake_pressed: bool,
    pub driver_steering_override: bool,
}

/// A single VHAL-modeled observation decoded from a CAN frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VhalObservation {
    pub property: VehicleProperty,
    pub area_id: protostar_types::AreaId,
    pub value: ObservationValue,
}

impl VhalObservation {
    pub const fn property_key(self) -> PropertyKey {
        PropertyKey::new(self.property, self.area_id)
    }
}

/// Fixed-capacity stack container for observations decoded from one CAN frame.
#[derive(Clone, Debug)]
pub struct DecodedCanFrame {
    items: [Option<VhalObservation>; 16],
    len: usize,
    pub safety_flags: Option<BodySafetyFlags>,
}

impl Default for DecodedCanFrame {
    fn default() -> Self {
        Self::new()
    }
}

impl DecodedCanFrame {
    pub const fn new() -> Self {
        Self {
            items: [None; 16],
            len: 0,
            safety_flags: None,
        }
    }

    pub fn push(&mut self, obs: VhalObservation) {
        if self.len < self.items.len() {
            self.items[self.len] = Some(obs);
            self.len += 1;
        }
    }

    pub const fn len(&self) -> usize {
        self.len
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = VhalObservation> + '_ {
        self.items[..self.len].iter().flatten().copied()
    }
}

/// ProtoStar 1.0 manifest and signal bindings for the VIP firmware (`vip.dbc.v1`).
pub mod vip_profile {
    use super::*;

    pub const SPEED: SignalBinding<VehicleSpeed> =
        SignalBinding::new(1, Encoding::U16, Some(0.01), Some(750));
    pub const DRIVER_DOOR_AJAR: SignalBinding<DriverDoorAjar> =
        SignalBinding::new(2, Encoding::Bool, None, None);
    pub const RPM: SignalBinding<EngineRpm> = SignalBinding::new(3, Encoding::U16, None, Some(750));
    pub const DRIVER_DOOR_LOCKED: SignalBinding<DriverDoorLocked> =
        SignalBinding::new(4, Encoding::Bool, None, None);

    /// Extended VHAL wire IDs beyond the 4 canonical `ProtoStarSignal` bindings.
    pub const WIRE_ID_GEAR_SELECTION: u16 = 5;
    pub const WIRE_ID_DOOR_AJAR_PASSENGER: u16 = 6;
    pub const WIRE_ID_DOOR_AJAR_REAR_LEFT: u16 = 7;
    pub const WIRE_ID_DOOR_AJAR_REAR_RIGHT: u16 = 8;
    pub const WIRE_ID_DOOR_AJAR_HOOD: u16 = 9;
    pub const WIRE_ID_DOOR_AJAR_TRUNK: u16 = 10;
    pub const WIRE_ID_DOOR_LOCK_PASSENGER: u16 = 11;
    pub const WIRE_ID_DOOR_LOCK_REAR_LEFT: u16 = 12;
    pub const WIRE_ID_DOOR_LOCK_REAR_RIGHT: u16 = 13;

    pub const SIGNALS: [SignalDef; 13] = [
        SPEED.as_manifest_entry(),
        DRIVER_DOOR_AJAR.as_manifest_entry(),
        RPM.as_manifest_entry(),
        DRIVER_DOOR_LOCKED.as_manifest_entry(),
        SignalDef {
            name: "transmission.gear",
            id: WIRE_ID_GEAR_SELECTION,
            kind: SignalKind::Integer,
            encoding: Encoding::I32,
            scale: None,
            unit: None,
            stale_after_ms: None,
        },
        SignalDef {
            name: "doors.ajar@row1_right",
            id: WIRE_ID_DOOR_AJAR_PASSENGER,
            kind: SignalKind::Boolean,
            encoding: Encoding::Bool,
            scale: None,
            unit: None,
            stale_after_ms: None,
        },
        SignalDef {
            name: "doors.ajar@row2_left",
            id: WIRE_ID_DOOR_AJAR_REAR_LEFT,
            kind: SignalKind::Boolean,
            encoding: Encoding::Bool,
            scale: None,
            unit: None,
            stale_after_ms: None,
        },
        SignalDef {
            name: "doors.ajar@row2_right",
            id: WIRE_ID_DOOR_AJAR_REAR_RIGHT,
            kind: SignalKind::Boolean,
            encoding: Encoding::Bool,
            scale: None,
            unit: None,
            stale_after_ms: None,
        },
        SignalDef {
            name: "doors.ajar@hood",
            id: WIRE_ID_DOOR_AJAR_HOOD,
            kind: SignalKind::Boolean,
            encoding: Encoding::Bool,
            scale: None,
            unit: None,
            stale_after_ms: None,
        },
        SignalDef {
            name: "doors.ajar@rear",
            id: WIRE_ID_DOOR_AJAR_TRUNK,
            kind: SignalKind::Boolean,
            encoding: Encoding::Bool,
            scale: None,
            unit: None,
            stale_after_ms: None,
        },
        SignalDef {
            name: "doors.locked@row1_right",
            id: WIRE_ID_DOOR_LOCK_PASSENGER,
            kind: SignalKind::Boolean,
            encoding: Encoding::Bool,
            scale: None,
            unit: None,
            stale_after_ms: None,
        },
        SignalDef {
            name: "doors.locked@row2_left",
            id: WIRE_ID_DOOR_LOCK_REAR_LEFT,
            kind: SignalKind::Boolean,
            encoding: Encoding::Bool,
            scale: None,
            unit: None,
            stale_after_ms: None,
        },
        SignalDef {
            name: "doors.locked@row2_right",
            id: WIRE_ID_DOOR_LOCK_REAR_RIGHT,
            kind: SignalKind::Boolean,
            encoding: Encoding::Bool,
            scale: None,
            unit: None,
            stale_after_ms: None,
        },
    ];

    pub const MANIFEST: ManifestDef<'static> = ManifestDef {
        adapter: AdapterInfo {
            name: "ProtoStar VIP MCU",
            profile: "vip.dbc.v1",
            firmware_version: "0.1.0",
        },
        write_mode: WriteMode::ListenOnly,
        signals: &SIGNALS,
    };
}

const DOOR_AREAS: [(u8, protostar_types::AreaId); 6] = [
    (0, area::DOOR_ROW_1_LEFT),
    (1, area::DOOR_ROW_1_RIGHT),
    (2, area::DOOR_ROW_2_LEFT),
    (3, area::DOOR_ROW_2_RIGHT),
    (4, area::DOOR_HOOD),
    (5, area::DOOR_REAR),
];

/// Decode a raw CAN frame using the `vip.dbc.v1` profile into VHAL observations.
pub fn decode_can_frame(frame: &CanFrame) -> DecodedCanFrame {
    let mut out = DecodedCanFrame::new();
    if frame.is_extended {
        return out;
    }

    match frame.id {
        CAN_ID_POWERTRAIN if frame.dlc >= 5 => {
            let speed_x100 = u16::from_le_bytes([frame.data[0], frame.data[1]]);
            let rpm = u16::from_le_bytes([frame.data[2], frame.data[3]]);
            let gear = decode_gear(frame.data[4]);

            out.push(VhalObservation {
                property: VehicleProperty::PerfVehicleSpeed,
                area_id: area::GLOBAL,
                value: ObservationValue::U16(speed_x100),
            });
            out.push(VhalObservation {
                property: VehicleProperty::EngineRpm,
                area_id: area::GLOBAL,
                value: ObservationValue::U16(rpm),
            });
            out.push(VhalObservation {
                property: VehicleProperty::GearSelection,
                area_id: area::GLOBAL,
                value: ObservationValue::I32(gear),
            });
        }
        CAN_ID_BODY_DOORS if frame.dlc >= 3 => {
            let ajar_mask = frame.data[0];
            let lock_mask = frame.data[1];
            let flags = frame.data[2];

            for (bit, area_id) in DOOR_AREAS {
                let ajar = (ajar_mask & (1 << bit)) != 0;
                out.push(VhalObservation {
                    property: VehicleProperty::DoorPos,
                    area_id,
                    value: ObservationValue::Bool(ajar),
                });
            }
            for (bit, area_id) in DOOR_AREAS[..4].iter().copied() {
                let locked = (lock_mask & (1 << bit)) != 0;
                out.push(VhalObservation {
                    property: VehicleProperty::DoorLock,
                    area_id,
                    value: ObservationValue::Bool(locked),
                });
            }
            out.safety_flags = Some(BodySafetyFlags {
                seatbelt_unbuckled: (flags & 0x01) != 0,
                driver_brake_pressed: (flags & 0x02) != 0,
                driver_steering_override: (flags & 0x04) != 0,
            });
        }
        _ => {}
    }

    out
}

const fn decode_gear(raw: u8) -> i32 {
    match raw {
        0 => VehicleGear::PARK,
        1 => VehicleGear::REVERSE,
        2 => VehicleGear::NEUTRAL,
        3 => VehicleGear::DRIVE,
        _ => VehicleGear::UNKNOWN,
    }
}

/// Cached vehicle state maintained in MCU RAM during pre-boot and runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CachedVehicleState {
    pub speed_kmh_x100: u16,
    pub engine_rpm: u16,
    pub gear: i32,
    pub door_ajar_mask: u8,
    pub door_lock_mask: u8,
    pub safety_flags: BodySafetyFlags,
}

impl Default for CachedVehicleState {
    fn default() -> Self {
        Self {
            speed_kmh_x100: 0,
            engine_rpm: 0,
            gear: VehicleGear::PARK,
            door_ajar_mask: 0,
            door_lock_mask: 0,
            safety_flags: BodySafetyFlags::default(),
        }
    }
}

impl CachedVehicleState {
    pub const fn any_door_ajar(&self) -> bool {
        self.door_ajar_mask != 0
    }
}

/// Bridges decoded CAN/VHAL observations to a ProtoStar 1.0 [`AdapterSession`].
#[derive(Clone, Debug)]
pub struct CanToProtoStarBridge {
    session: AdapterSession,
    cache: CachedVehicleState,
}

impl Default for CanToProtoStarBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl CanToProtoStarBridge {
    pub const fn new() -> Self {
        Self {
            session: AdapterSession::new(),
            cache: CachedVehicleState {
                speed_kmh_x100: 0,
                engine_rpm: 0,
                gear: VehicleGear::PARK,
                door_ajar_mask: 0,
                door_lock_mask: 0,
                safety_flags: BodySafetyFlags {
                    seatbelt_unbuckled: false,
                    driver_brake_pressed: false,
                    driver_steering_override: false,
                },
            },
        }
    }

    pub const fn session(&self) -> &AdapterSession {
        &self.session
    }

    pub const fn cache(&self) -> &CachedVehicleState {
        &self.cache
    }

    /// Reset the ProtoStar session (e.g. when Linux reboots or UART disconnects).
    pub fn reset_session(&mut self) {
        self.session.reset();
    }

    /// Feed incoming UART/USB RX bytes from `starship-vehicled`.
    ///
    /// When a `HELLO` packet completes, encodes `MANIFEST` + `SOURCE_STATUS` into `out`
    /// and returns `Ok(Some(bytes_written))`.
    pub fn feed_rx(&mut self, bytes: &[u8], out: &mut [u8]) -> Result<Option<usize>, Error> {
        if self.session.feed_rx(bytes) {
            let written = self.session.begin_session_from_def(
                &vip_profile::MANIFEST,
                SourceStatus::READY,
                out,
            )?;
            Ok(Some(written))
        } else {
            Ok(None)
        }
    }

    /// Decode a CAN frame, update the RAM cache, and encode ProtoStar `OBSERVATION`
    /// packets into `out` if the session is active.
    pub fn process_can_frame(
        &mut self,
        frame: &CanFrame,
        out: &mut [u8],
    ) -> Result<(DecodedCanFrame, usize), Error> {
        let decoded = decode_can_frame(frame);
        self.update_cache(&decoded);

        if !self.session.is_active() || !self.session.source_ready() {
            return Ok((decoded, 0));
        }

        let mut offset = 0usize;
        for obs in decoded.iter() {
            let mut pkt = [0u8; MAX_PACKET];
            let len = self.encode_vhal_observation(obs, &mut pkt)?;
            if len > 0 {
                if offset + len > out.len() {
                    return Err(Error::BufferTooSmall);
                }
                out[offset..offset + len].copy_from_slice(&pkt[..len]);
                offset += len;
            }
        }
        Ok((decoded, offset))
    }

    /// Encode a single [`VhalObservation`] into a COBS + CRC-16 `OBSERVATION` packet.
    pub fn encode_vhal_observation(
        &mut self,
        obs: VhalObservation,
        out: &mut [u8],
    ) -> Result<usize, Error> {
        match (obs.property, obs.area_id, obs.value) {
            (VehicleProperty::PerfVehicleSpeed, area::GLOBAL, ObservationValue::U16(v)) => {
                self.session.encode_signal(
                    &vip_profile::SPEED,
                    VehicleSpeed::from_kmh_x100(u32::from(v)),
                    out,
                )
            }
            (VehicleProperty::EngineRpm, area::GLOBAL, ObservationValue::U16(v)) => {
                self.session
                    .encode_signal(&vip_profile::RPM, EngineRpm::from(v), out)
            }
            (VehicleProperty::DoorPos, area::DOOR_ROW_1_LEFT, ObservationValue::Bool(v)) => self
                .session
                .encode_signal(&vip_profile::DRIVER_DOOR_AJAR, DriverDoorAjar(v), out),
            (VehicleProperty::DoorLock, area::DOOR_ROW_1_LEFT, ObservationValue::Bool(v)) => self
                .session
                .encode_signal(&vip_profile::DRIVER_DOOR_LOCKED, DriverDoorLocked(v), out),
            _ => {
                let Some(wire_id) = wire_id_for_vhal(obs.property, obs.area_id) else {
                    return Ok(0);
                };
                self.session
                    .encode_raw_observation(wire_id, obs.value, out)
            }
        }
    }

    fn update_cache(&mut self, decoded: &DecodedCanFrame) {
        if let Some(flags) = decoded.safety_flags {
            self.cache.safety_flags = flags;
        }
        for obs in decoded.iter() {
            match (obs.property, obs.area_id, obs.value) {
                (VehicleProperty::PerfVehicleSpeed, area::GLOBAL, ObservationValue::U16(v)) => {
                    self.cache.speed_kmh_x100 = v;
                }
                (VehicleProperty::EngineRpm, area::GLOBAL, ObservationValue::U16(v)) => {
                    self.cache.engine_rpm = v;
                }
                (VehicleProperty::GearSelection, area::GLOBAL, ObservationValue::I32(v)) => {
                    self.cache.gear = v;
                }
                (VehicleProperty::DoorPos, area_id, ObservationValue::Bool(ajar)) => {
                    set_door_bit(&mut self.cache.door_ajar_mask, area_id, ajar);
                }
                (VehicleProperty::DoorLock, area_id, ObservationValue::Bool(locked)) => {
                    set_door_bit(&mut self.cache.door_lock_mask, area_id, locked);
                }
                _ => {}
            }
        }
    }
}

fn set_door_bit(mask: &mut u8, area_id: protostar_types::AreaId, value: bool) {
    for (bit, id) in DOOR_AREAS {
        if id == area_id {
            if value {
                *mask |= 1 << bit;
            } else {
                *mask &= !(1 << bit);
            }
            return;
        }
    }
}

const fn wire_id_for_vhal(
    property: VehicleProperty,
    area_id: protostar_types::AreaId,
) -> Option<u16> {
    match (property, area_id) {
        (VehicleProperty::GearSelection, area::GLOBAL) => {
            Some(vip_profile::WIRE_ID_GEAR_SELECTION)
        }
        (VehicleProperty::DoorPos, area::DOOR_ROW_1_RIGHT) => {
            Some(vip_profile::WIRE_ID_DOOR_AJAR_PASSENGER)
        }
        (VehicleProperty::DoorPos, area::DOOR_ROW_2_LEFT) => {
            Some(vip_profile::WIRE_ID_DOOR_AJAR_REAR_LEFT)
        }
        (VehicleProperty::DoorPos, area::DOOR_ROW_2_RIGHT) => {
            Some(vip_profile::WIRE_ID_DOOR_AJAR_REAR_RIGHT)
        }
        (VehicleProperty::DoorPos, area::DOOR_HOOD) => Some(vip_profile::WIRE_ID_DOOR_AJAR_HOOD),
        (VehicleProperty::DoorPos, area::DOOR_REAR) => Some(vip_profile::WIRE_ID_DOOR_AJAR_TRUNK),
        (VehicleProperty::DoorLock, area::DOOR_ROW_1_RIGHT) => {
            Some(vip_profile::WIRE_ID_DOOR_LOCK_PASSENGER)
        }
        (VehicleProperty::DoorLock, area::DOOR_ROW_2_LEFT) => {
            Some(vip_profile::WIRE_ID_DOOR_LOCK_REAR_LEFT)
        }
        (VehicleProperty::DoorLock, area::DOOR_ROW_2_RIGHT) => {
            Some(vip_profile::WIRE_ID_DOOR_LOCK_REAR_RIGHT)
        }
        _ => None,
    }
}
