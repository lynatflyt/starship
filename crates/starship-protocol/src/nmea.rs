//! Real NMEA 0183 sentence validation, parsing (`GGA`/`RMC`), and encoding.

use crate::location_ipc::{FixQuality, LocationFix, LocationSourceKind};

const KNOTS_TO_MPS: f64 = 0.514_444;

/// Computes the NMEA 0183 XOR checksum over the body (between `$` and `*`).
pub fn checksum(body: &str) -> u8 {
    body.bytes().fold(0u8, |acc, b| acc ^ b)
}

/// Validates a full NMEA 0183 sentence (`$...*HH`) and returns the body between `$` and `*`.
pub fn validate_sentence(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix('$')?;
    let (body, hex) = rest.split_once('*')?;
    if hex.len() != 2 {
        return None;
    }
    let expected = u8::from_str_radix(hex, 16).ok()?;
    (checksum(body) == expected).then_some(body)
}

#[derive(Clone, Debug, PartialEq)]
pub struct GgaSentence {
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub fix_quality: u8,
    pub satellites: Option<u8>,
    pub hdop: Option<f32>,
    pub altitude_m: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RmcSentence {
    pub active: bool,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub speed_mps: f64,
    pub heading_deg: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum NmeaSentence {
    Gga(GgaSentence),
    Rmc(RmcSentence),
    Other,
}

fn parse_nmea_coord(value: &str, hemi: &str, deg_digits: usize) -> Option<f64> {
    if value.len() <= deg_digits {
        return None;
    }
    let deg: f64 = value[..deg_digits].parse().ok()?;
    let min: f64 = value[deg_digits..].parse().ok()?;
    let mut decimal = deg + (min / 60.0);
    match hemi {
        "N" | "E" => {}
        "S" | "W" => decimal = -decimal,
        _ => return None,
    }
    Some(decimal)
}

fn format_nmea_lat(lat: f64) -> (String, char) {
    let hemi = if lat >= 0.0 { 'N' } else { 'S' };
    let abs = lat.abs();
    let deg = abs.floor() as u32;
    let min = (abs - deg as f64) * 60.0;
    (format!("{deg:02}{min:07.4}"), hemi)
}

fn format_nmea_lon(lon: f64) -> (String, char) {
    let hemi = if lon >= 0.0 { 'E' } else { 'W' };
    let abs = lon.abs();
    let deg = abs.floor() as u32;
    let min = (abs - deg as f64) * 60.0;
    (format!("{deg:03}{min:07.4}"), hemi)
}

/// Parses a single checksummed NMEA 0183 line.
pub fn parse_sentence(line: &str) -> Option<NmeaSentence> {
    let body = validate_sentence(line)?;
    let fields: Vec<&str> = body.split(',').collect();
    let talker_sentence = *fields.first()?;
    if talker_sentence.len() < 5 {
        return Some(NmeaSentence::Other);
    }
    let kind = &talker_sentence[talker_sentence.len() - 3..];
    match kind {
        "GGA" => {
            if fields.len() < 10 {
                return None;
            }
            let lat = parse_nmea_coord(fields[2], fields[3], 2);
            let lon = parse_nmea_coord(fields[4], fields[5], 3);
            let fix_quality = fields[6].parse::<u8>().unwrap_or(0);
            let satellites = fields[7].parse::<u8>().ok();
            let hdop = fields[8].parse::<f32>().ok();
            let altitude_m = fields[9].parse::<f64>().ok();
            Some(NmeaSentence::Gga(GgaSentence {
                lat,
                lon,
                fix_quality,
                satellites,
                hdop,
                altitude_m,
            }))
        }
        "RMC" => {
            if fields.len() < 9 {
                return None;
            }
            let active = fields[2] == "A";
            let lat = parse_nmea_coord(fields[3], fields[4], 2);
            let lon = parse_nmea_coord(fields[5], fields[6], 3);
            let speed_knots = fields[7].parse::<f64>().unwrap_or(0.0);
            let heading_deg = fields[8].parse::<f64>().unwrap_or(0.0);
            Some(NmeaSentence::Rmc(RmcSentence {
                active,
                lat,
                lon,
                speed_mps: (speed_knots * KNOTS_TO_MPS).max(0.0),
                heading_deg: heading_deg.rem_euclid(360.0),
            }))
        }
        _ => Some(NmeaSentence::Other),
    }
}

/// Encodes a checksummed `$GNGGA` sentence terminated with `\r\n`.
pub fn encode_gga(
    utc_hhmmss: &str,
    lat: f64,
    lon: f64,
    fix_quality: u8,
    satellites: u8,
    hdop: f32,
    altitude_m: f64,
) -> String {
    let (lat_s, lat_h) = format_nmea_lat(lat);
    let (lon_s, lon_h) = format_nmea_lon(lon);
    let body = format!(
        "GNGGA,{utc_hhmmss},{lat_s},{lat_h},{lon_s},{lon_h},{fix_quality},{satellites:02},{hdop:.1},{altitude_m:.1},M,0.0,M,,"
    );
    let csum = checksum(&body);
    format!("${body}*{csum:02X}\r\n")
}

/// Encodes a checksummed `$GNRMC` sentence terminated with `\r\n`.
pub fn encode_rmc(
    utc_hhmmss: &str,
    utc_ddmmyy: &str,
    active: bool,
    lat: f64,
    lon: f64,
    speed_mps: f64,
    heading_deg: f64,
) -> String {
    let status = if active { 'A' } else { 'V' };
    let (lat_s, lat_h) = format_nmea_lat(lat);
    let (lon_s, lon_h) = format_nmea_lon(lon);
    let speed_knots = (speed_mps / KNOTS_TO_MPS).max(0.0);
    let course = heading_deg.rem_euclid(360.0);
    let body = format!(
        "GNRMC,{utc_hhmmss},{status},{lat_s},{lat_h},{lon_s},{lon_h},{speed_knots:.2},{course:.1},{utc_ddmmyy},,,A"
    );
    let csum = checksum(&body);
    format!("${body}*{csum:02X}\r\n")
}

/// Merges incoming `GGA` and `RMC` sentences from a GNSS stream into unified `LocationFix` updates.
#[derive(Debug, Default)]
pub struct NmeaAccumulator {
    lat: Option<f64>,
    lon: Option<f64>,
    altitude_m: f64,
    speed_mps: f64,
    heading_deg: f64,
    accuracy_m: f32,
    quality: FixQuality,
    satellites: Option<u8>,
}

impl NmeaAccumulator {
    pub fn apply(&mut self, sentence: NmeaSentence, timestamp_ms: u64) -> Option<LocationFix> {
        match sentence {
            NmeaSentence::Gga(gga) => {
                if let (Some(lat), Some(lon)) = (gga.lat, gga.lon) {
                    self.lat = Some(lat);
                    self.lon = Some(lon);
                }
                if let Some(alt) = gga.altitude_m {
                    self.altitude_m = alt;
                }
                self.satellites = gga.satellites;
                if let Some(hdop) = gga.hdop {
                    self.accuracy_m = (hdop * 2.5).clamp(1.0, 100.0);
                }
                self.quality = if gga.fix_quality == 0 {
                    FixQuality::NoFix
                } else if gga.altitude_m.is_some() && gga.satellites.unwrap_or(0) >= 4 {
                    FixQuality::Fix3D
                } else {
                    FixQuality::Fix2D
                };
            }
            NmeaSentence::Rmc(rmc) => {
                if !rmc.active {
                    self.quality = FixQuality::NoFix;
                    return None;
                }
                if let (Some(lat), Some(lon)) = (rmc.lat, rmc.lon) {
                    self.lat = Some(lat);
                    self.lon = Some(lon);
                }
                self.speed_mps = rmc.speed_mps;
                self.heading_deg = rmc.heading_deg;
                if self.quality == FixQuality::NoFix {
                    self.quality = FixQuality::Fix2D;
                }
                if self.accuracy_m == 0.0 {
                    self.accuracy_m = 5.0;
                }
            }
            NmeaSentence::Other => return None,
        }

        let (lat, lon) = (self.lat?, self.lon?);
        if self.quality == FixQuality::NoFix {
            return None;
        }
        Some(LocationFix {
            lat,
            lon,
            altitude_m: self.altitude_m,
            speed_mps: self.speed_mps,
            heading_deg: self.heading_deg,
            accuracy_m: if self.accuracy_m > 0.0 {
                self.accuracy_m
            } else {
                5.0
            },
            timestamp_ms,
            source: LocationSourceKind::HardwareGnss,
            quality: self.quality,
            satellites: self.satellites,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_and_parse_gga_rmc_roundtrip() {
        let gga = encode_gga("232500.00", 37.7955, -122.3937, 1, 11, 1.4, 12.3);
        let rmc = encode_rmc("232500.00", "101226", true, 37.7955, -122.3937, 13.4, 315.5);

        let mut acc = NmeaAccumulator::default();
        let parsed_gga = parse_sentence(&gga).expect("valid GGA");
        let parsed_rmc = parse_sentence(&rmc).expect("valid RMC");
        let _ = acc.apply(parsed_gga, 1000);
        let fix = acc.apply(parsed_rmc, 1000).expect("valid fix");

        assert!((fix.lat - 37.7955).abs() < 1e-4);
        assert!((fix.lon - (-122.3937)).abs() < 1e-4);
        assert!((fix.altitude_m - 12.3).abs() < 0.2);
        assert!((fix.speed_mps - 13.4).abs() < 0.1);
        assert!((fix.heading_deg - 315.5).abs() < 0.2);
        assert_eq!(fix.satellites, Some(11));
        assert_eq!(fix.quality, FixQuality::Fix3D);
        assert_eq!(fix.source, LocationSourceKind::HardwareGnss);
    }

    #[test]
    fn rejects_bad_checksum() {
        assert!(parse_sentence(
            "$GNGGA,123519,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,*00"
        )
        .is_none());
    }
}
