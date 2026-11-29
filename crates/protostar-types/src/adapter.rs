use crate::{
    wire::{encode_frame, HelloMatcher},
    Error, ManifestDef, ObservationValue, ProtoStarSignal, SignalBinding, SourceStatus,
    KIND_HEARTBEAT, KIND_MANIFEST, KIND_OBSERVATION, KIND_SOURCE_STATUS, MAX_PAYLOAD,
};

/// `no_std` ProtoStar 1.0 adapter glue.
///
/// Tracks `HELLO` detection, monotonic 16-bit sequence numbers, and source
/// continuity, formatting ready-to-send COBS + CRC-16 frames into caller-owned buffers.
#[derive(Clone, Debug)]
pub struct AdapterSession {
    active: bool,
    sequence: u16,
    source_ready: bool,
    hello: HelloMatcher,
}

impl Default for AdapterSession {
    fn default() -> Self {
        Self::new()
    }
}

impl AdapterSession {
    pub const fn new() -> Self {
        Self {
            active: false,
            sequence: 0,
            source_ready: false,
            hello: HelloMatcher::new(),
        }
    }

    pub const fn is_active(&self) -> bool {
        self.active
    }

    pub const fn source_ready(&self) -> bool {
        self.source_ready
    }

    pub const fn sequence(&self) -> u16 {
        self.sequence
    }

    /// Drop active session state (e.g. when serial/USB link disconnects).
    pub fn reset(&mut self) {
        self.active = false;
        self.sequence = 0;
        self.hello.reset();
    }

    /// Feed incoming RX bytes from the host link. Returns `true` if a `HELLO`
    /// packet completed (at which point the caller should call [`Self::begin_session`]).
    pub fn feed_rx(&mut self, bytes: &[u8]) -> bool {
        self.hello.push_slice(bytes)
    }

    /// Feed one RX byte from an interrupt handler or polling loop.
    pub fn feed_rx_byte(&mut self, byte: u8) -> bool {
        self.hello.push_byte(byte)
    }

    /// Start a new ProtoStar session after receiving `HELLO`:
    /// resets sequence to `0`, encodes a delimited `MANIFEST` packet (`seq = 0`),
    /// and immediately appends `SOURCE_STATUS` (`seq = 1`) into `out`.
    pub fn begin_session(
        &mut self,
        manifest_json: &[u8],
        source_status: impl Into<SourceStatus>,
        out: &mut [u8],
    ) -> Result<usize, Error> {
        let manifest_len = encode_frame(KIND_MANIFEST, 0, manifest_json, out, true)?;
        let ready = source_status.into().ready;
        self.active = true;
        self.sequence = 1;
        self.source_ready = ready;
        let status_len = encode_frame(
            KIND_SOURCE_STATUS,
            1,
            &[u8::from(ready)],
            &mut out[manifest_len..],
            false,
        )?;
        Ok(manifest_len + status_len)
    }

    /// Convenience wrapper that renders `def` into JSON on the stack and starts the session.
    pub fn begin_session_from_def(
        &mut self,
        def: &ManifestDef<'_>,
        source_status: impl Into<SourceStatus>,
        out: &mut [u8],
    ) -> Result<usize, Error> {
        let mut json_buf = [0u8; MAX_PAYLOAD];
        let json = def.encode_json(&mut json_buf)?;
        self.begin_session(json, source_status, out)
    }

    /// Emit `SOURCE_STATUS` (`0` = continuity unavailable, `1` = source ready).
    pub fn encode_source_status(
        &mut self,
        source_status: impl Into<SourceStatus>,
        out: &mut [u8],
    ) -> Result<usize, Error> {
        if !self.active {
            return Err(Error::SessionInactive);
        }
        let ready = source_status.into().ready;
        self.source_ready = ready;
        let seq = self.next_sequence();
        encode_frame(KIND_SOURCE_STATUS, seq, &[u8::from(ready)], out, false)
    }

    /// Emit `HEARTBEAT` to keep an idle session alive.
    pub fn encode_heartbeat(&mut self, out: &mut [u8]) -> Result<usize, Error> {
        if !self.active {
            return Err(Error::SessionInactive);
        }
        let seq = self.next_sequence();
        encode_frame(KIND_HEARTBEAT, seq, &[], out, false)
    }

    /// Cast/convert a canonical signal into the bound wire encoding and encode an
    /// `OBSERVATION` frame into `out`.
    pub fn encode_signal<T: ProtoStarSignal>(
        &mut self,
        binding: &SignalBinding<T>,
        value: impl Into<T>,
        out: &mut [u8],
    ) -> Result<usize, Error> {
        if !self.active {
            return Err(Error::SessionInactive);
        }
        if !self.source_ready {
            return Err(Error::SourceUnavailable);
        }
        let encoded_value = value
            .into()
            .encode_observation(binding.encoding, binding.scale)?;
        self.encode_raw_observation(binding.id, encoded_value, out)
    }

    /// Encode an explicit wire ID + typed `ObservationValue` into an `OBSERVATION` packet.
    pub fn encode_raw_observation(
        &mut self,
        signal_id: u16,
        value: ObservationValue,
        out: &mut [u8],
    ) -> Result<usize, Error> {
        if !self.active {
            return Err(Error::SessionInactive);
        }
        if !self.source_ready {
            return Err(Error::SourceUnavailable);
        }
        let mut payload = [0u8; 6];
        payload[..2].copy_from_slice(&signal_id.to_le_bytes());
        let val_len = value.encode_le(&mut payload[2..])?;
        let seq = self.next_sequence();
        encode_frame(KIND_OBSERVATION, seq, &payload[..2 + val_len], out, false)
    }

    fn next_sequence(&mut self) -> u16 {
        self.sequence = self.sequence.wrapping_add(1);
        self.sequence
    }
}
