//! Pure PTP (ISO 15740) encoding/decoding. No I/O, no platform code.

pub mod op {
    pub const GET_DEVICE_INFO: u16 = 0x1001;
    pub const GET_OBJECT: u16 = 0x1009;
    pub const DELETE_OBJECT: u16 = 0x100B;
    pub const GET_DEVICE_PROP_DESC: u16 = 0x1014;
    pub const GET_DEVICE_PROP_VALUE: u16 = 0x1015;
    pub const SET_DEVICE_PROP_VALUE: u16 = 0x1016;
    pub const TERMINATE_OPEN_CAPTURE: u16 = 0x1018;
    pub const INITIATE_OPEN_CAPTURE: u16 = 0x101C;
}

pub mod rc {
    pub const OK: u16 = 0x2001;
    pub const DEVICE_BUSY: u16 = 0x2019;

    pub fn name(code: u16) -> &'static str {
        match code {
            0x2001 => "OK",
            0x2002 => "General Error",
            0x2005 => "Operation Not Supported",
            0x2009 => "Invalid Object Handle",
            0x200F => "Access Denied",
            0x2019 => "Device Busy",
            0x201D => "Invalid Parameter",
            0x201E => "Session Already Open",
            0x2024 => "Invalid TransactionID",
            _ => "",
        }
    }
}

/// Fujifilm vendor device properties (names as used by libgphoto2).
pub mod fuji {
    /// 0x0001 = camera has priority, 0x0002 = PC/USB has priority.
    pub const PRIORITY_MODE: u16 = 0xD207;
    /// Live-view frames are fetched with GetObject on this pseudo handle.
    pub const LIVEVIEW_HANDLE: u32 = 0x8000_0001;
    /// Live-view image size: 1 = XGA (1024x768), 2 = VGA (640x480, the
    /// X-T4's default), 3 = QVGA. Not listed in the X-T4's DeviceInfo, but it
    /// answers to it; measured 29 fps at XGA.
    pub const LIVEVIEW_SIZE: u16 = 0xD174;
    pub const LIVEVIEW_SIZE_XGA: u16 = 1;
    pub const VENDOR_EXTENSION_ID: u32 = 0x0000_000E;
}

const TYPE_COMMAND: u16 = 1;
const TYPE_DATA: u16 = 2;
const TYPE_RESPONSE: u16 = 3;
const HEADER: usize = 12;

/// Build a PTP command container: len, type=1, code, transaction id, params.
pub fn command(code: u16, transaction_id: u32, params: &[u32]) -> Vec<u8> {
    assert!(params.len() <= 5, "PTP allows at most 5 parameters");
    let len = HEADER + 4 * params.len();
    let mut v = Vec::with_capacity(len);
    v.extend_from_slice(&(len as u32).to_le_bytes());
    v.extend_from_slice(&TYPE_COMMAND.to_le_bytes());
    v.extend_from_slice(&code.to_le_bytes());
    v.extend_from_slice(&transaction_id.to_le_bytes());
    for p in params {
        v.extend_from_slice(&p.to_le_bytes());
    }
    v
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub code: u16,
    pub params: Vec<u32>,
}

impl Response {
    pub fn is_ok(&self) -> bool {
        self.code == rc::OK
    }
}

/// Parse a PTP response container. Returns None if it is not a well-formed response.
pub fn parse_response(buf: &[u8]) -> Option<Response> {
    if buf.len() < HEADER || u16_at(buf, 4)? != TYPE_RESPONSE {
        return None;
    }
    // The length field comes from the device: keep it within the buffer and past the header.
    let len = (u32_at(buf, 0)? as usize).clamp(HEADER, buf.len());
    let params = buf[HEADER..len].chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
    Some(Response { code: u16_at(buf, 6)?, params })
}

/// The data phase may or may not carry its 12-byte container header depending on
/// the transport; strip it when present.
pub fn strip_data_header(buf: &[u8]) -> &[u8] {
    if buf.len() >= HEADER && u16_at(buf, 4) == Some(TYPE_DATA) && u32_at(buf, 0).map(|l| l as usize) == Some(buf.len())
    {
        &buf[HEADER..]
    } else {
        buf
    }
}

/// Find the first complete JPEG (SOI..EOI) inside a buffer. Fujifilm live-view
/// objects may carry a vendor header in front of the JPEG.
pub fn find_jpeg(buf: &[u8]) -> Option<&[u8]> {
    let start = buf.windows(3).position(|w| w == [0xFF, 0xD8, 0xFF])?;
    let end = buf.windows(2).rposition(|w| w == [0xFF, 0xD9])?;
    (end > start).then(|| &buf[start..end + 2])
}

#[derive(Debug, Default, Clone)]
pub struct DeviceInfo {
    pub standard_version: u16,
    pub vendor_extension_id: u32,
    pub vendor_extension_desc: String,
    pub functional_mode: u16,
    pub operations: Vec<u16>,
    pub events: Vec<u16>,
    pub properties: Vec<u16>,
    pub manufacturer: String,
    pub model: String,
    pub device_version: String,
    pub serial: String,
}

impl DeviceInfo {
    pub fn supports_op(&self, code: u16) -> bool {
        self.operations.contains(&code)
    }
    pub fn supports_prop(&self, code: u16) -> bool {
        self.properties.contains(&code)
    }
}

pub fn parse_device_info(buf: &[u8]) -> Option<DeviceInfo> {
    let mut r = Reader { buf, pos: 0 };
    let standard_version = r.u16()?;
    let vendor_extension_id = r.u32()?;
    let _vendor_extension_version = r.u16()?;
    let vendor_extension_desc = r.string()?;
    let functional_mode = r.u16()?;
    let operations = r.u16_array()?;
    let events = r.u16_array()?;
    let properties = r.u16_array()?;
    let _capture_formats = r.u16_array()?;
    let _image_formats = r.u16_array()?;
    Some(DeviceInfo {
        standard_version,
        vendor_extension_id,
        vendor_extension_desc,
        functional_mode,
        operations,
        events,
        properties,
        manufacturer: r.string()?,
        model: r.string()?,
        device_version: r.string()?,
        serial: r.string().unwrap_or_default(),
    })
}

/// Allowed values of a device property.
#[derive(Debug, Clone, PartialEq)]
pub enum PropForm {
    None,
    Range { min: i64, max: i64, step: i64 },
    Enum(Vec<i64>),
}

/// A parsed DevicePropDesc (strings are reported with value 0 and `text` set).
#[derive(Debug, Clone, PartialEq)]
pub struct PropDesc {
    pub code: u16,
    pub data_type: u16,
    pub writable: bool,
    pub current: i64,
    pub text: Option<String>,
    pub form: PropForm,
}

/// Parse a GetDevicePropDesc (0x1014) data phase. Integer types only, plus strings.
pub fn parse_prop_desc(buf: &[u8]) -> Option<PropDesc> {
    let mut r = Reader { buf, pos: 0 };
    let code = r.u16()?;
    let data_type = r.u16()?;
    let writable = r.u8()? == 1;
    if data_type == 0xFFFF {
        let _default = r.string()?;
        let text = r.string()?;
        return Some(PropDesc { code, data_type, writable, current: 0, text: Some(text), form: PropForm::None });
    }
    let _default = r.value(data_type)?;
    let current = r.value(data_type)?;
    let form = match r.u8().unwrap_or(0) {
        1 => PropForm::Range { min: r.value(data_type)?, max: r.value(data_type)?, step: r.value(data_type)? },
        2 => {
            let n = r.u16()? as usize;
            PropForm::Enum((0..n).map(|_| r.value(data_type)).collect::<Option<_>>()?)
        }
        _ => PropForm::None,
    };
    Some(PropDesc { code, data_type, writable, current, text: None, form })
}

/// Encode an integer as PTP data type `t` (little-endian), for SetDevicePropValue.
pub fn encode_value(t: u16, v: i64) -> Vec<u8> {
    match t {
        1 | 2 => vec![v as u8],
        3 | 4 => (v as u16).to_le_bytes().to_vec(),
        5 | 6 => (v as u32).to_le_bytes().to_vec(),
        _ => (v as u64).to_le_bytes().to_vec(),
    }
}

fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn u8(&mut self) -> Option<u8> {
        let v = *self.buf.get(self.pos)?;
        self.pos += 1;
        Some(v)
    }
    fn u16(&mut self) -> Option<u16> {
        let v = u16_at(self.buf, self.pos)?;
        self.pos += 2;
        Some(v)
    }
    fn u32(&mut self) -> Option<u32> {
        let v = u32_at(self.buf, self.pos)?;
        self.pos += 4;
        Some(v)
    }
    /// Read one integer of PTP data type `t` (1..=8), widened to i64.
    fn value(&mut self, t: u16) -> Option<i64> {
        Some(match t {
            1 => self.u8()? as i8 as i64,
            2 => self.u8()? as i64,
            3 => self.u16()? as i16 as i64,
            4 => self.u16()? as i64,
            5 => self.u32()? as i32 as i64,
            6 => self.u32()? as i64,
            7 | 8 => {
                let lo = self.u32()? as u64;
                let hi = self.u32()? as u64;
                (hi << 32 | lo) as i64
            }
            _ => return None,
        })
    }
    fn u16_array(&mut self) -> Option<Vec<u16>> {
        let n = self.u32()? as usize;
        if n > self.buf.len().saturating_sub(self.pos) / 2 {
            return None;
        }
        (0..n).map(|_| self.u16()).collect()
    }
    /// PTP string: u8 char count (including NUL), then UTF-16LE code units.
    fn string(&mut self) -> Option<String> {
        let n = self.u8()? as usize;
        let mut units = (0..n).map(|_| self.u16()).collect::<Option<Vec<u16>>>()?;
        while units.last() == Some(&0) {
            units.pop();
        }
        Some(String::from_utf16_lossy(&units))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ptp_str(s: &str) -> Vec<u8> {
        if s.is_empty() {
            return vec![0];
        }
        let units: Vec<u16> = s.encode_utf16().chain([0]).collect();
        let mut v = vec![units.len() as u8];
        units.iter().for_each(|u| v.extend_from_slice(&u.to_le_bytes()));
        v
    }
    fn arr(xs: &[u16]) -> Vec<u8> {
        let mut v = (xs.len() as u32).to_le_bytes().to_vec();
        xs.iter().for_each(|x| v.extend_from_slice(&x.to_le_bytes()));
        v
    }

    #[test]
    fn response_with_bad_length_does_not_panic() {
        // Length field 4 (shorter than the header) and 0xFFFF (longer than the buffer).
        for len in [4u32, 0xFFFF] {
            let mut b = len.to_le_bytes().to_vec();
            b.extend_from_slice(&TYPE_RESPONSE.to_le_bytes());
            b.extend_from_slice(&rc::OK.to_le_bytes());
            b.extend_from_slice(&[1, 0, 0, 0, 7, 0, 0, 0]);
            let r = parse_response(&b).unwrap();
            assert_eq!(r.code, rc::OK);
        }
    }

    #[test]
    fn command_layout() {
        let c = command(op::GET_OBJECT, 7, &[fuji::LIVEVIEW_HANDLE]);
        assert_eq!(c.len(), 16);
        assert_eq!(&c[0..4], &16u32.to_le_bytes());
        assert_eq!(&c[4..6], &1u16.to_le_bytes());
        assert_eq!(&c[6..8], &0x1009u16.to_le_bytes());
        assert_eq!(&c[8..12], &7u32.to_le_bytes());
        assert_eq!(&c[12..16], &0x8000_0001u32.to_le_bytes());
    }

    #[test]
    fn response_roundtrip() {
        let mut r = 16u32.to_le_bytes().to_vec();
        r.extend_from_slice(&3u16.to_le_bytes());
        r.extend_from_slice(&0x2001u16.to_le_bytes());
        r.extend_from_slice(&9u32.to_le_bytes());
        r.extend_from_slice(&42u32.to_le_bytes());
        let p = parse_response(&r).unwrap();
        assert!(p.is_ok());
        assert_eq!(p.params, vec![42]);
        assert!(parse_response(&command(1, 1, &[])).is_none(), "command is not a response");
    }

    #[test]
    fn strips_data_header_only_when_present() {
        let payload = [1u8, 2, 3];
        let mut d = 15u32.to_le_bytes().to_vec();
        d.extend_from_slice(&2u16.to_le_bytes());
        d.extend_from_slice(&0x1009u16.to_le_bytes());
        d.extend_from_slice(&1u32.to_le_bytes());
        d.extend_from_slice(&payload);
        assert_eq!(strip_data_header(&d), &payload);
        assert_eq!(strip_data_header(&payload), &payload);
    }

    #[test]
    fn finds_jpeg_behind_vendor_header() {
        let mut b = vec![0u8; 8];
        b.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 0xFF, 0xD9]);
        assert_eq!(find_jpeg(&b).unwrap().len(), 8);
        assert!(find_jpeg(&[1, 2, 3]).is_none());
    }

    #[test]
    fn parses_enum_prop_desc() {
        let mut b = Vec::new();
        b.extend_from_slice(&0xD207u16.to_le_bytes());
        b.extend_from_slice(&4u16.to_le_bytes()); // u16
        b.push(1); // get/set
        b.extend_from_slice(&1u16.to_le_bytes()); // default
        b.extend_from_slice(&2u16.to_le_bytes()); // current
        b.push(2); // enum
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        let d = parse_prop_desc(&b).unwrap();
        assert_eq!((d.code, d.current, d.writable), (0xD207, 2, true));
        assert_eq!(d.form, PropForm::Enum(vec![1, 2]));
    }

    #[test]
    fn parses_range_prop_desc_with_signed_type() {
        let mut b = Vec::new();
        b.extend_from_slice(&0x5010u16.to_le_bytes());
        b.extend_from_slice(&3u16.to_le_bytes()); // i16
        b.push(0);
        b.extend_from_slice(&0i16.to_le_bytes());
        b.extend_from_slice(&(-300i16).to_le_bytes());
        b.push(1);
        for v in [-3000i16, 3000, 333] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        let d = parse_prop_desc(&b).unwrap();
        assert_eq!(d.current, -300);
        assert!(!d.writable);
        assert_eq!(d.form, PropForm::Range { min: -3000, max: 3000, step: 333 });
    }

    #[test]
    fn parses_device_info() {
        let mut b = Vec::new();
        b.extend_from_slice(&100u16.to_le_bytes());
        b.extend_from_slice(&fuji::VENDOR_EXTENSION_ID.to_le_bytes());
        b.extend_from_slice(&100u16.to_le_bytes());
        b.extend(ptp_str("fujifilm.co.jp: 1.0;"));
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend(arr(&[op::GET_DEVICE_INFO, op::INITIATE_OPEN_CAPTURE]));
        b.extend(arr(&[0x4002]));
        b.extend(arr(&[fuji::PRIORITY_MODE]));
        b.extend(arr(&[]));
        b.extend(arr(&[0x3801]));
        b.extend(ptp_str("FUJIFILM"));
        b.extend(ptp_str("X-T4"));
        b.extend(ptp_str("2.10"));
        b.extend(ptp_str("ABC123"));
        let d = parse_device_info(&b).unwrap();
        assert_eq!(d.model, "X-T4");
        assert_eq!(d.manufacturer, "FUJIFILM");
        assert_eq!(d.serial, "ABC123");
        assert!(d.supports_op(op::INITIATE_OPEN_CAPTURE));
        assert!(d.supports_prop(fuji::PRIORITY_MODE));
        assert!(parse_device_info(&b[..10]).is_none(), "truncated input must not panic");
    }
}
