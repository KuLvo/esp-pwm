use embedded_storage::{ReadStorage, Storage};
use esp_storage::FlashStorage;

const WIFI_CFG_ADDR: u32 = 0xE000;
const WIFI_CFG_MAGIC: u32 = 0x4641_4E57; // "FANW"

const OTADATA_0_ADDR: u32 = 0xF000;
const OTADATA_1_ADDR: u32 = 0x10000;
const OTA_0_ADDR: u32 = 0x20000;
const OTA_1_ADDR: u32 = 0x200000;
const OTA_SLOT_SIZE: u32 = 0x1E0000;

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

pub fn save_wifi_cfg(flash: &mut FlashStorage<'_>, ssid: &[u8], pass: &[u8]) {
    let mut buf = [0u8; 108];
    buf[0..4].copy_from_slice(&WIFI_CFG_MAGIC.to_le_bytes());
    let slen = ssid.len().min(32);
    let plen = pass.len().min(64);
    buf[4] = slen as u8;
    buf[5] = plen as u8;
    buf[8..8 + slen].copy_from_slice(&ssid[..slen]);
    buf[40..40 + plen].copy_from_slice(&pass[..plen]);
    let c = crc32(&buf[0..104]);
    buf[104..108].copy_from_slice(&c.to_le_bytes());
    let _ = flash.write(WIFI_CFG_ADDR, &buf);
}

pub fn load_wifi_cfg(flash: &mut FlashStorage<'_>) -> Option<([u8; 32], usize, [u8; 64], usize)> {
    let mut buf = [0u8; 108];
    flash.read(WIFI_CFG_ADDR, &mut buf).ok()?;
    let magic = u32::from_le_bytes(buf[0..4].try_into().ok()?);
    if magic != WIFI_CFG_MAGIC {
        return None;
    }
    let c = u32::from_le_bytes(buf[104..108].try_into().ok()?);
    if c != crc32(&buf[0..104]) {
        return None;
    }
    let slen = (buf[4] as usize).min(32);
    let plen = (buf[5] as usize).min(64);
    let mut ssid = [0u8; 32];
    let mut pass = [0u8; 64];
    ssid[..slen].copy_from_slice(&buf[8..8 + slen]);
    pass[..plen].copy_from_slice(&buf[40..40 + plen]);
    Some((ssid, slen, pass, plen))
}

fn read_otadata_seq(flash: &mut FlashStorage<'_>, addr: u32) -> Option<u32> {
    let mut buf = [0u8; 32];
    flash.read(addr, &mut buf).ok()?;
    let seq = u32::from_le_bytes(buf[0..4].try_into().ok()?);
    let crc = u32::from_le_bytes(buf[28..32].try_into().ok()?);
    if seq == 0xFFFF_FFFF || crc != crc32(&buf[0..4]) {
        return None;
    }
    Some(seq)
}

pub fn target_ota_slot(flash: &mut FlashStorage<'_>) -> (u32, u32, u32) {
    let s0 = read_otadata_seq(flash, OTADATA_0_ADDR);
    let s1 = read_otadata_seq(flash, OTADATA_1_ADDR);
    match (s0, s1) {
        (Some(a), Some(b)) if b > a => (OTA_0_ADDR, OTADATA_0_ADDR, b + 1),
        (Some(a), _) => (OTA_1_ADDR, OTADATA_1_ADDR, a + 1),
        (None, Some(b)) => (OTA_0_ADDR, OTADATA_0_ADDR, b + 1),
        (None, None) => (OTA_1_ADDR, OTADATA_1_ADDR, 1),
    }
}

pub fn confirm_running_image(flash: &mut FlashStorage<'_>) {
    let s0 = read_otadata_seq(flash, OTADATA_0_ADDR);
    let s1 = read_otadata_seq(flash, OTADATA_1_ADDR);
    let active_addr = match (s0, s1) {
        (Some(a), Some(b)) if b > a => OTADATA_1_ADDR,
        (Some(_), _) => OTADATA_0_ADDR,
        (None, Some(_)) => OTADATA_1_ADDR,
        (None, None) => return,
    };
    let mut buf = [0u8; 32];
    if flash.read(active_addr, &mut buf).is_ok() {
        let state = u32::from_le_bytes(buf[24..28].try_into().unwrap_or([0xFF; 4]));
        // 0 = NEW, 1 = PENDING_VERIFY -> mark VALID (2)
        if state == 0 || state == 1 {
            buf[24..28].copy_from_slice(&2u32.to_le_bytes());
            let _ = flash.write(active_addr, &buf);
        }
    }
}

pub struct OtaSession {
    slot_addr: u32,
    otadata_addr: u32,
    next_seq: u32,
    total_size: u32,
    written: u32,
    active: bool,
}

impl OtaSession {
    pub fn new() -> Self {
        Self {
            slot_addr: OTA_1_ADDR,
            otadata_addr: OTADATA_1_ADDR,
            next_seq: 1,
            total_size: 0,
            written: 0,
            active: false,
        }
    }

    /// Handle a COBS-encoded OTA packet. Returns `(resp_len, should_reboot)`.
    pub fn handle_cobs_frame(
        &mut self,
        raw_cobs: &[u8],
        flash: &mut FlashStorage<'_>,
        out_buf: &mut [u8],
    ) -> Option<(usize, bool)> {
        let mut dec = [0u8; 600];
        let n = cobs::decode(raw_cobs, &mut dec).ok()?;
        let pkt = &dec[..n];
        let &cmd = pkt.first()?;

        let mut resp = [0u8; 16];
        let mut resp_len = 2usize;
        let mut should_reboot = false;

        match cmd {
            // Begin: [0x01, total_size: u32 LE]
            0x01 if pkt.len() >= 5 => {
                let total_size = u32::from_le_bytes(pkt[1..5].try_into().ok()?);
                let (slot, otadata, nseq) = target_ota_slot(flash);
                self.slot_addr = slot;
                self.otadata_addr = otadata;
                self.next_seq = nseq;
                self.total_size = total_size;
                self.written = 0;
                self.active = total_size > 0 && total_size <= OTA_SLOT_SIZE;
                resp[0] = 0x01;
                resp[1] = self.active as u8;
            }
            // Chunk: [0x02, offset: u32 LE, data...]
            0x02 if pkt.len() >= 5 => {
                let offset = u32::from_le_bytes(pkt[1..5].try_into().ok()?);
                let data = &pkt[5..];
                let ok = if self.active && offset == self.written {
                    let addr = self.slot_addr + offset;
                    if flash.write(addr, data).is_ok() {
                        self.written += data.len() as u32;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                resp[0] = 0x02;
                resp[1] = ok as u8;
                resp[2..6].copy_from_slice(&self.written.to_le_bytes());
                resp_len = 6;
            }
            // End: [0x03]
            0x03 => {
                let ok = self.active && self.written == self.total_size;
                resp[0] = 0x03;
                resp[1] = ok as u8;
            }
            // Apply: [0x04]
            0x04 => {
                let ok = if self.active && self.written == self.total_size {
                    let mut ota_entry = [0xFFu8; 32];
                    ota_entry[0..4].copy_from_slice(&self.next_seq.to_le_bytes());
                    // 0 = ESP_OTA_IMG_NEW: bootloader will auto-rollback if new firmware fails to confirm
                    ota_entry[24..28].copy_from_slice(&0u32.to_le_bytes());
                    let c = crc32(&ota_entry[0..4]);
                    ota_entry[28..32].copy_from_slice(&c.to_le_bytes());
                    flash.write(self.otadata_addr, &ota_entry).is_ok()
                } else {
                    false
                };
                if ok {
                    should_reboot = true;
                }
                resp[0] = 0x04;
                resp[1] = ok as u8;
            }
            _ => {
                resp[0] = 0xFF;
                resp[1] = 0;
            }
        }

        let enc_len = cobs::encode(&resp[..resp_len], out_buf);
        out_buf[enc_len] = 0;
        Some((enc_len + 1, should_reboot))
    }
}
