// SPDX-License-Identifier: GPL-3.0-or-later

//! A CH555 keyboard with either the Evision bootloader or QMK in flash, and the WCH bootloader in
//! the chip. Bootloader behavior is based on disassembly and recorded sessions with real keyboards.
//! Requests that violate the protocol fail the test, even if a real keyboard would ignore them.

use std::time::Duration;

use flash_core::image::ch555::{BACKUP_SIZE, CODE_SIZE, FLASH_SIZE, PAGE};
use flash_core::keyboard::CH555_STOCK_ID;
use flash_core::protocol::{evision, wch};
use flash_core::{Cause, HidChannel, UsbId};

use super::{Reply, Request, program};

const APP: usize = 0x2800;
const APP_END: usize = 0xEFC0;
const MARKER_ADDRESS: usize = 0x27C0;
const MARKER: [u8; 4] = [0xAA, 0x55, 0x33, 0xCC];

const LJMP: u8 = 0x02;
const CHECKER_ADDRESS: usize = 0xEE80;
const CHECKER_FIRST_PAGE: usize = 0xEFBC;
/// Expected CRC register value after processing data that ends with its own CRC-32.
const CRC_RESIDUE: u32 = 0xDEBB_20E3;
const CHECKER_ERROR: u8 = 0xCE;
const CHECKER_DONE: u8 = 0xCD;
const STALE_REPLY: [u8; 16] = [0x90; 16];
/// Leftover reply-buffer bytes observed in place of the UID on a real keyboard.
const STALE_UID: [u8; 8] = [0xAB, 0xE1, 0x34, 0x5E, 0x9E, 0x4D, 0xFA, 0xBC];

/// The checker's CRC-32 register (reflected, polynomial 0xEDB88320, initial value 0xFFFFFFFF, no
/// final XOR).
pub fn crc_register(data: &[u8]) -> u32 {
    let mut register = u32::MAX;
    for &byte in data {
        register ^= u32::from(byte);
        for _ in 0..8 {
            let carry = register & 1 != 0;
            register >>= 1;
            if carry {
                register ^= 0xEDB8_8320;
            }
        }
    }
    register
}

#[derive(Debug)]
pub struct Ch555 {
    pub flash: Vec<u8>,
    /// Whether the WCH bootloader can read flash after being started by firmware. On the K580, it
    /// can only do so after power-up.
    pub reads_after_jump: bool,
    pub uid: [u8; 8],
    /// Runnable QMK images and their USB IDs. The keyboard does not appear on USB if flash contains
    /// any other firmware.
    pub firmware: Vec<(Vec<u8>, UsbId)>,
    /// How the simulated QMK firmware responds to raw HID flash-read requests.
    pub raw_read: RawRead,
    /// Simulates QMK saving settings mid-read: `(address, count)` mutates the byte at `address`
    /// after each read covering it, up to `count` times.
    pub saves_during_read: Option<(usize, usize)>,
    /// Number of stock firmware replies that do not reach the computer.
    pub lost_replies: usize,
    /// Number of upcoming stock-firmware or raw HID requests whose reply is preceded by an input
    /// report meant for another program (all programs with the interface open receive every
    /// report).
    pub foreign_reports: usize,
    /// Count of upcoming PROGRAM packets that the WCH bootloader will reject.
    pub rejected_programs: usize,
    /// Count of raw HID requests QMK will answer before it stops responding.
    pub raw_replies_left: Option<usize>,
    /// Flips a bit the next time this address is programmed.
    pub corrupt_address: Option<usize>,
    /// The end of every reply from the Evision bootloader.
    pub fingerprint: [u8; 4],
    /// Whether the WCH bootloader's routines match version 2.3.0, the only version the checker can
    /// call into.
    pub known_bootloader: bool,
    /// Remaining times QMK will immediately re-enter the WCH bootloader on startup (reset or
    /// power-up), simulating Esc being held down.
    pub esc_held: usize,
    /// Number of upcoming READ_CONFIG replies that carry stale bytes instead of the UID. Each uses
    /// different bytes from the last.
    pub stale_uid: usize,
    /// If true, a power cut during the checker occurs during its self-erase (after writing the
    /// first page) rather than while writing the first page.
    pub power_fails_in_self_erase: bool,
    pub power_failing: bool,
    /// Bytes 6-21 of the READ_CONFIG reply in xRAM. The WCH bootloader only overwrites them in
    /// sessions where it can read flash, allowing the checker to leave its result there.
    stale_reply: [u8; 16],
    /// Queued input report belonging to another program, returned ahead of the next reply.
    foreign: Option<Vec<u8>>,
    evision_bootloader: Vec<u8>,
    stock_app: Vec<u8>,
    mode: Mode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawRead {
    Supported,
    /// No response, matching older `default` keymaps.
    NoReply,
    /// Refuse the request while echoing the remaining bytes, matching older `via` keymaps.
    RefusedWithEcho,
    /// Refuse the request with a zero-filled reply, matching the older K580 `macro` keymap.
    Refused,
}

#[derive(Debug)]
enum Mode {
    /// Flash contains no runnable firmware, so the keyboard does not appear on USB.
    Nothing,
    Stock {
        reply: Option<Vec<u8>>,
    },
    Evision(Evision),
    Wch(Box<Wch>),
    Qmk {
        id: UsbId,
        reply: Option<Vec<u8>>,
    },
}

impl Ch555 {
    /// Creates a keyboard with the Evision bootloader and stock firmware in `flash`.
    pub fn new(flash: Vec<u8>, reads_after_jump: bool, uid: [u8; 8]) -> Self {
        assert_eq!(flash.len(), FLASH_SIZE);
        Self {
            reads_after_jump,
            uid,
            firmware: Vec::new(),
            raw_read: RawRead::Supported,
            saves_during_read: None,
            lost_replies: 0,
            foreign_reports: 0,
            raw_replies_left: None,
            rejected_programs: 0,
            corrupt_address: None,
            fingerprint: [0x00, 0x11, 0x22, 0x33],
            known_bootloader: true,
            esc_held: 0,
            stale_uid: 0,
            power_fails_in_self_erase: false,
            power_failing: false,
            stale_reply: STALE_REPLY,
            foreign: None,
            evision_bootloader: flash[..MARKER_ADDRESS].to_vec(),
            stock_app: flash[APP..CODE_SIZE].to_vec(),
            flash,
            mode: Mode::Nothing,
        }
    }

    pub fn usb_id(&self) -> Option<UsbId> {
        match self.mode {
            Mode::Nothing => None,
            Mode::Stock { .. } => Some(CH555_STOCK_ID),
            Mode::Evision(_) => Some(evision::BOOTLOADER_ID),
            Mode::Wch(_) => Some(wch::BOOTLOADER_ID),
            Mode::Qmk { id, .. } => Some(id),
        }
    }

    /// Returns the HID channel exposed in the current mode, if any.
    pub fn hid_channel(&self) -> Option<HidChannel> {
        match self.mode {
            Mode::Stock { .. } | Mode::Evision(_) => Some(HidChannel::Evision),
            Mode::Qmk { .. } => Some(HidChannel::Raw),
            Mode::Nothing | Mode::Wch(_) => None,
        }
    }

    /// The chip starts the WCH bootloader if the first two bytes of flash are 0.
    pub fn power_up(&mut self) {
        self.stale_reply = STALE_REPLY;
        if self.flash[..2] == [0, 0] {
            self.mode = Mode::Wch(Wch::new(true));
        } else {
            self.start_firmware();
            self.check_esc();
        }
    }

    pub fn jump_to_wch_bootloader(&mut self) {
        assert!(matches!(self.mode, Mode::Qmk { .. }), "{:?}", self.mode);
        self.mode = Mode::Wch(Wch::new(false));
    }

    /// Execution starts at 0x0000. If the first two bytes are erased, they run as NOPs, falling
    /// through into either the jump to the checker or code that fails to start.
    fn reset(&mut self) {
        let jump = [LJMP, (CHECKER_ADDRESS >> 8) as u8, CHECKER_ADDRESS as u8];
        if self.flash[..2] != [0, 0] {
            self.start_firmware();
        } else if self.flash[2..5] == jump
            && self.flash[CHECKER_ADDRESS..].starts_with(wch::CHECKER)
        {
            self.run_checker();
        } else {
            self.mode = Mode::Nothing;
        }
        self.check_esc();
    }

    /// Simulates QMK entering the WCH bootloader at startup when Esc is held.
    fn check_esc(&mut self) {
        if self.esc_held > 0 && matches!(self.mode, Mode::Qmk { .. }) {
            self.esc_held -= 1;
            self.mode = Mode::Wch(Wch::new(false));
        }
    }

    /// Mirrors `checker.asm` in `qmk-8051`: checks the CRC-32 of 0x0040-0xEFFF and the bootloader
    /// version, then writes the first page from its copy (bytes 2-63, then 0-1), reading each part
    /// back.
    fn run_checker(&mut self) {
        let register = crc_register(&self.flash[PAGE..CODE_SIZE]);
        self.stale_reply[12..].copy_from_slice(&register.to_le_bytes());
        let reason = if register != CRC_RESIDUE {
            1
        } else if !self.known_bootloader {
            2
        } else {
            let page = self.flash[CHECKER_FIRST_PAGE..CHECKER_FIRST_PAGE + PAGE].to_vec();
            self.flash[..PAGE].fill(0);
            let power_failing = self.power_failing;
            self.power_failing &= !self.power_fails_in_self_erase;
            let mut matches = true;
            for part in [2..PAGE, 0..2] {
                if !matches {
                    break;
                }
                self.program(part.start, &page[part.clone()]);
                if self.power_failing {
                    self.mode = Mode::Nothing;
                    return;
                }
                matches = self.flash[part.clone()] == page[part];
            }
            self.power_failing = power_failing;
            if matches {
                self.stale_reply[0] = CHECKER_DONE;
                self.erase(CHECKER_ADDRESS, CODE_SIZE);
                if self.power_failing {
                    self.mode = Mode::Nothing;
                    return;
                }
                self.start_firmware();
                return;
            }
            self.flash[..PAGE].fill(0);
            3
        };
        self.stale_reply[..2].copy_from_slice(&[CHECKER_ERROR, reason]);
        self.mode = Mode::Wch(Wch::new(false));
    }

    fn start_firmware(&mut self) {
        self.mode = if self.flash.starts_with(&self.evision_bootloader) {
            let app = &self.flash[APP..CODE_SIZE];
            if !self.flash[MARKER_ADDRESS..].starts_with(&MARKER) {
                Mode::Evision(Evision::default())
            } else if app == self.stock_app {
                Mode::Stock { reply: None }
            } else if app.starts_with(evision::STEPPING_STONE) {
                Mode::Wch(Wch::new(false))
            } else {
                Mode::Nothing
            }
        } else {
            let image = self
                .firmware
                .iter()
                .find(|(image, _)| self.flash.starts_with(image));
            match image {
                Some(&(_, id)) => Mode::Qmk { id, reply: None },
                None => Mode::Nothing,
            }
        };
    }

    pub fn request(&mut self, request: &Request, now: Duration) -> Reply {
        let mode = std::mem::replace(&mut self.mode, Mode::Nothing);
        let (mode, reply) = match mode {
            Mode::Nothing => (Mode::Nothing, Reply::none()),
            Mode::Stock { reply } => self.stock_request(reply, request),
            Mode::Evision(mut evision) => {
                let reply = self.evision_request(&mut evision, request, now);
                (Mode::Evision(evision), reply)
            }
            Mode::Wch(mut wch) => {
                let reply = self.wch_request(&mut wch, request, now);
                (Mode::Wch(wch), reply)
            }
            Mode::Qmk { id, reply } => {
                let (pending, reply) = self.raw_request(reply, request);
                (Mode::Qmk { id, reply: pending }, reply)
            }
        };
        self.mode = mode;
        if reply.restarted {
            self.reset();
        }
        reply
    }

    /// Pages are erased from the lowest address up.
    fn erase(&mut self, start: usize, end: usize) {
        let pages = (end - start) / PAGE;
        let pages = if self.power_failing { pages / 2 } else { pages };
        self.flash[start..start + pages * PAGE].fill(0);
    }

    fn program(&mut self, address: usize, data: &[u8]) {
        program(&mut self.flash, address, data, self.power_failing);
        if let Some(corrupt) = self.corrupt_address
            && (address..address + data.len()).contains(&corrupt)
        {
            self.flash[corrupt] ^= 0x01;
            self.corrupt_address = None;
        }
    }

    fn stock_request(&mut self, pending: Option<Vec<u8>>, request: &Request) -> (Mode, Reply) {
        let stock = |reply| Mode::Stock { reply };
        match request {
            Request::Write(report) => {
                assert_eq!((report.len(), report[0]), (64, 0x04));
                if report[1..3] == [0xEE, 0xEE] {
                    assert_zeros(&report[3..]);
                    self.erase_marker_page();
                    return (stock(None), Reply::restarted());
                }
                let sum: u16 = report[3..].iter().copied().map(u16::from).sum();
                let len = usize::from(report[4]);
                assert_eq!(report[1..3], sum.to_le_bytes(), "wrong checksum");
                assert_eq!(report[3], 0x10, "unknown command");
                assert!((1..=0x36).contains(&len), "read of {len} bytes");
                assert_zeros(&report[7..]);
                let offset = u16::from_le_bytes([report[5], report[6]]);
                let read = |offset: u16| {
                    let address = usize::from(offset.wrapping_add(0xA700));
                    let mut reply = report.clone();
                    reply[5..7].copy_from_slice(&offset.to_le_bytes());
                    for (index, byte) in reply[8..8 + len].iter_mut().enumerate() {
                        *byte = self.flash[(address + index) % FLASH_SIZE];
                    }
                    reply
                };
                let reply = read(offset);
                if self.lost_replies > 0 {
                    self.lost_replies -= 1;
                    return (stock(None), Reply::done());
                }
                // Simulate a reply to an unrelated lighting-data read.
                let foreign = read(offset ^ 0x0100);
                self.queue_foreign(foreign);
                (stock(Some(reply)), Reply::done())
            }
            Request::Read => match self.foreign.take() {
                Some(foreign) => (stock(pending), Reply::data(foreign)),
                None => (stock(None), pending.map_or_else(Reply::none, Reply::data)),
            },
            _ => panic!("unexpected {request:02X?}"),
        }
    }

    fn erase_marker_page(&mut self) {
        self.flash[MARKER_ADDRESS..APP].fill(0);
    }

    fn raw_request(
        &mut self,
        pending: Option<Vec<u8>>,
        request: &Request,
    ) -> (Option<Vec<u8>>, Reply) {
        match request {
            Request::Write(report) => {
                assert_eq!((report.len(), report[0]), (33, 0));
                let request = &report[1..];
                assert_eq!(request[0], 0x82, "unknown command");
                assert_zeros(&request[4..]);
                let mut reply = vec![0; 33];
                if let Some(left) = &mut self.raw_replies_left {
                    if *left == 0 {
                        return (None, Reply::done());
                    }
                    *left -= 1;
                }
                // Simulate VIA's unhandled-request reply triggered by another program.
                let mut foreign = vec![0; 33];
                foreign[1..5].copy_from_slice(&[0xFF, 0x12, 0x34, 0x05]);
                self.queue_foreign(foreign);
                match self.raw_read {
                    RawRead::NoReply => return (None, Reply::done()),
                    RawRead::RefusedWithEcho => {
                        reply[1..].copy_from_slice(request);
                        reply[1] = 0xFF;
                    }
                    RawRead::Refused => reply[1] = 0xFF,
                    RawRead::Supported => self.read_flash(request, &mut reply[1..]),
                }
                (Some(reply), Reply::done())
            }
            Request::Read => match self.foreign.take() {
                Some(foreign) => (pending, Reply::data(foreign)),
                None => (None, pending.map_or_else(Reply::none, Reply::data)),
            },
            _ => panic!("unexpected {request:02X?}"),
        }
    }

    fn queue_foreign(&mut self, report: Vec<u8>) {
        if self.foreign_reports > 0 {
            self.foreign_reports -= 1;
            self.foreign = Some(report);
        }
    }

    /// Handles a raw HID flash-read request, mirroring `redragon_ch555.c` in `qmk-8051`.
    fn read_flash(&mut self, request: &[u8], reply: &mut [u8]) {
        let address = usize::from(u16::from_le_bytes([request[1], request[2]]));
        let len = usize::from(request[3]);
        if !(1..=28).contains(&len) || address + len > BACKUP_SIZE {
            reply[0] = 0xFF;
            return;
        }
        reply[..4].copy_from_slice(&request[..4]);
        reply[4..4 + len].copy_from_slice(&self.flash[address..address + len]);
        if let Some((changed, saves)) = &mut self.saves_during_read
            && (address..address + len).contains(changed)
            && *saves > 0
        {
            self.flash[*changed] ^= 0x01;
            *saves -= 1;
        }
    }
}

/// Fails the test if any unused request bytes are non-zero.
fn assert_zeros(unused: &[u8]) {
    assert!(
        unused.iter().all(|&byte| byte == 0),
        "unused bytes are {unused:02X?}"
    );
}

const EVISION_ERASE_TIME: Duration = Duration::from_secs(7);
/// Time to erase 960 pages at 8 ms each (the datasheet maximum).
const WCH_ERASE_TIME: Duration = Duration::from_millis(960 * 8);
/// Minimum time between packets. The bootloader's actual limit is unknown, so this matches the gap
/// used with real keyboards.
const MIN_PACKET_GAP: Duration = Duration::from_millis(30);

#[derive(Debug, Default)]
struct Evision {
    state: EvisionState,
    command: u8,
    status: [u8; 4],
    busy_until: Duration,
    sum: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum EvisionState {
    #[default]
    Started,
    Greeted,
    Erased,
    Receiving {
        address: usize,
        packets: usize,
    },
    Received,
    Complete,
}

impl Ch555 {
    fn evision_request(
        &mut self,
        evision: &mut Evision,
        request: &Request,
        now: Duration,
    ) -> Reply {
        match request {
            Request::SetFeature(report) => {
                assert_eq!((report.len(), report[0]), (65, 0));
                assert!(now >= evision.busy_until, "sent too early");
                let data = &report[1..];
                if let EvisionState::Receiving { address, packets } = evision.state {
                    self.receive_packet(evision, address, packets, data);
                    evision.busy_until = now + MIN_PACKET_GAP;
                    return Reply::done();
                }
                assert_eq!(data[1..3], [0xAA, 0x55]);
                if data[0] == 0x05 {
                    assert_eq!(evision.state, EvisionState::Complete);
                    assert_zeros(&data[3..]);
                    return Reply::restarted();
                }
                evision.command = data[0];
                evision.status = match self.evision_command(evision, data, now) {
                    Ok(()) => [0xFA; 4],
                    Err(status) => status,
                };
                Reply::done()
            }
            Request::GetFeature {
                report_id: 0,
                len: 65,
            } => {
                // The bootloader does not respond while erasing flash.
                if now < evision.busy_until {
                    return Reply::stall();
                }
                let mut reply = vec![0; 65];
                reply[1..4].copy_from_slice(&[evision.command, 0xAA, 0x55]);
                reply[5..9].copy_from_slice(&evision.status);
                reply[9..13].copy_from_slice(&self.fingerprint);
                Reply::data(reply)
            }
            _ => panic!("unexpected {request:02X?}"),
        }
    }

    fn evision_command(
        &mut self,
        evision: &mut Evision,
        data: &[u8],
        now: Duration,
    ) -> Result<(), [u8; 4]> {
        let state = match (data[0], evision.state) {
            (0x01, _) => {
                assert_zeros(&data[3..]);
                EvisionState::Greeted
            }
            (0x02, EvisionState::Greeted) => {
                assert_zeros(&data[3..]);
                self.erase_marker_page();
                self.erase(APP, APP_END);
                evision.busy_until = now + EVISION_ERASE_TIME;
                EvisionState::Erased
            }
            (0x03, EvisionState::Erased) => {
                let address = usize::from(u16::from_le_bytes([data[4], data[5]]));
                let packets = usize::from(u16::from_le_bytes([data[8], data[9]]));
                assert_eq!(address, APP);
                assert!(
                    (1..=(APP_END - APP) / 64).contains(&packets),
                    "{packets} packets"
                );
                assert_zeros(&[&data[3..4], &data[6..8], &data[10..]].concat());
                evision.sum = 0;
                EvisionState::Receiving { address, packets }
            }
            (0x04, EvisionState::Received) => {
                assert_zeros(&[&data[3..8], &data[12..]].concat());
                if data[8..12] != evision.sum.to_le_bytes() {
                    return Err(evision.sum.to_le_bytes());
                }
                self.program(MARKER_ADDRESS, &MARKER);
                EvisionState::Complete
            }
            (command, state) => panic!("command {command:02X} while {state:?}"),
        };
        evision.state = state;
        Ok(())
    }

    fn receive_packet(
        &mut self,
        evision: &mut Evision,
        address: usize,
        packets: usize,
        data: &[u8],
    ) {
        self.program(address, data);
        let written = &self.flash[address..address + data.len()];
        evision.sum += written.iter().copied().map(u32::from).sum::<u32>();
        evision.state = match packets - 1 {
            0 => EvisionState::Received,
            packets => EvisionState::Receiving {
                address: address + data.len(),
                packets,
            },
        };
    }
}

#[derive(Debug)]
struct Wch {
    from_power_up: bool,
    /// Writes are rejected until an erase.
    locked: bool,
    /// Set when the configuration is read.
    write_enabled: bool,
    verify_failed: bool,
    uid_sum: u8,
    key: [u8; 8],
    page: Vec<u8>,
    reply: Option<Vec<u8>>,
    /// When the reply is ready.
    ready_at: Duration,
}

impl Wch {
    fn new(from_power_up: bool) -> Box<Self> {
        Box::new(Self {
            from_power_up,
            locked: true,
            write_enabled: false,
            verify_failed: false,
            uid_sum: 0,
            // The real key is random until a seed is sent.
            key: [0x3C; 8],
            page: Vec::new(),
            reply: None,
            ready_at: Duration::ZERO,
        })
    }
}

impl Ch555 {
    fn wch_request(&mut self, wch: &mut Wch, request: &Request, now: Duration) -> Reply {
        match request {
            Request::BulkRead => {
                let reply = wch.reply.take().expect("a read without a command");
                Reply::data(reply).after(wch.ready_at.saturating_sub(now))
            }
            Request::BulkWrite(packet) => {
                assert_eq!(wch.reply, None, "the last reply was not read");
                let len = usize::from(u16::from_le_bytes([packet[1], packet[2]]));
                let payload = &packet[3..];
                assert_eq!(len, payload.len(), "the length field of {packet:02X?}");
                if packet[0] == 0xA2 {
                    assert_eq!(payload, [1]);
                    return Reply::restarted();
                }
                if packet[0] == 0xA4 {
                    wch.ready_at = now + WCH_ERASE_TIME;
                }
                let data = self.wch_command(wch, packet[0], payload);
                let mut reply = vec![packet[0], 0xBC];
                reply.extend((data.len() as u16).to_le_bytes());
                reply.extend(data);
                wch.reply = Some(reply);
                Reply::done()
            }
            _ => panic!("unexpected {request:02X?}"),
        }
    }

    fn wch_command(&mut self, wch: &mut Wch, command: u8, payload: &[u8]) -> Vec<u8> {
        let reads_flash = wch.from_power_up || self.reads_after_jump;
        let status = |status: u8| vec![status, 0];
        match command {
            0xA1 => {
                assert_eq!(payload, b"\x55\x11MCU ISP & WCH.CN");
                if reads_flash {
                    vec![0x55, 0x11]
                } else {
                    status(0xF1)
                }
            }
            0xA3 => {
                assert!(payload.len() >= 30, "seed of {} bytes", payload.len());
                let (seventh, fifth) = (payload.len() / 7, payload.len() / 5);
                let seed = [
                    4 * seventh,
                    fifth,
                    seventh,
                    6 * seventh,
                    3 * seventh,
                    3 * fifth,
                    5 * seventh,
                ];
                for (key, index) in wch.key.iter_mut().zip(seed) {
                    *key = payload[index] ^ wch.uid_sum;
                }
                wch.key[7] = wch.key[0].wrapping_add(0x55);
                status(wch.key.iter().fold(0, |sum, &byte| sum.wrapping_add(byte)))
            }
            0xA4 => {
                assert!(wch.write_enabled, "the configuration was not read");
                assert_eq!(payload, [60], "erase size in KB");
                self.erase(0, CODE_SIZE);
                wch.locked = false;
                wch.verify_failed = false;
                wch.page.clear();
                status(0)
            }
            0xA5 if self.rejected_programs > 0 => {
                self.rejected_programs -= 1;
                status(0xFE)
            }
            0xA5 => {
                assert!(!wch.locked, "write without an erase");
                let (address, data) = wch_data(wch.key, payload);
                assert_eq!(address % PAGE, wch.page.len(), "packets are not contiguous");
                wch.page.extend(data);
                let page_address = address / PAGE * PAGE;
                if wch.page.len() >= PAGE {
                    let rest = wch.page.split_off(PAGE);
                    assert!(page_address + PAGE <= CODE_SIZE);
                    let page = std::mem::replace(&mut wch.page, rest);
                    self.program(page_address, &page);
                }
                status(0)
            }
            0xA9 => {
                assert!(wch.write_enabled, "the configuration was not read");
                self.erase(CODE_SIZE, BACKUP_SIZE);
                wch.page.clear();
                status(0)
            }
            0xAA => {
                let (address, data) = wch_data(wch.key, payload);
                let address = address | 0xF000;
                assert_eq!(address % PAGE, wch.page.len(), "packets are not contiguous");
                wch.page.extend(data);
                let page_address = address / PAGE * PAGE;
                if wch.page.len() >= PAGE {
                    let rest = wch.page.split_off(PAGE);
                    assert!(page_address + PAGE <= BACKUP_SIZE);
                    let page = std::mem::replace(&mut wch.page, rest);
                    self.program(page_address, &page);
                }
                status(0)
            }
            0xA6 if wch.verify_failed => status(0xFE),
            0xA6 => {
                let (address, data) = wch_data(wch.key, payload);
                assert!(data.len().is_multiple_of(8), "{} bytes", data.len());
                if reads_flash && self.flash[address..].starts_with(&data) {
                    return status(0);
                }
                wch.verify_failed = true;
                status(0xF5)
            }
            0xA7 => {
                wch.write_enabled = true;
                wch.uid_sum = self.uid.iter().fold(0, |sum, &byte| sum.wrapping_add(byte));
                assert_eq!(payload, [0x1F, 0]);
                let mut reply = vec![0x1F, 0];
                if reads_flash {
                    let config = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0xC2, 0x06, 0xFB];
                    let version = [0x00, 0x02, 0x03, 0x00];
                    self.stale_reply[..12].copy_from_slice(&config);
                    self.stale_reply[12..].copy_from_slice(&version);
                }
                let config = &mut self.stale_reply[4];
                *config = *config & !0x20 | u8::from(wch.from_power_up) << 5;
                reply.extend(self.stale_reply);
                if self.stale_uid > 0 {
                    self.stale_uid -= 1;
                    let mut stale = STALE_UID;
                    stale[7] ^= self.stale_uid as u8;
                    reply.extend(stale);
                } else {
                    reply.extend(self.uid);
                }
                reply
            }
            _ => panic!("command {command:02X}"),
        }
    }
}

fn wch_data(key: [u8; 8], payload: &[u8]) -> (usize, Vec<u8>) {
    let address = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
    assert_zeros(&payload[4..5]);
    let data = payload[5..].iter().zip(key.iter().cycle());
    (address as usize, data.map(|(d, k)| d ^ k).collect())
}

pub fn is_mismatch_at(cause: &Cause, corrupt: usize) -> bool {
    matches!(cause, Cause::Mismatch { address } if (*address..*address + 56).contains(&corrupt))
}
