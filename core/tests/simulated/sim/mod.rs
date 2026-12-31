// SPDX-License-Identifier: GPL-3.0-or-later

//! Simulated keyboards and a simulated computer whose clock only advances while the code under
//! test waits.

pub mod ch555;
pub mod sh68f90a;

use std::cell::{Ref, RefCell, RefMut};
use std::io;
use std::rc::Rc;
use std::time::Duration;

use flash_core::protocol::wch;
use flash_core::{BulkDevice, HidChannel, HidDevice, Host, UsbDevice, UsbId};

use ch555::Ch555;
use sh68f90a::Sh68f90a;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Write(Vec<u8>),
    Read,
    SetFeature(Vec<u8>),
    GetFeature { report_id: u8, len: usize },
    BulkWrite(Vec<u8>),
    BulkRead,
}

pub struct Reply {
    pub data: io::Result<Vec<u8>>,
    /// The chip restarted, so the device disconnects and reappears.
    pub restarted: bool,
    /// How long the chip takes to send this reply.
    pub delay: Duration,
}

impl Reply {
    pub fn data(data: Vec<u8>) -> Self {
        Self {
            data: Ok(data),
            restarted: false,
            delay: Duration::ZERO,
        }
    }

    pub fn done() -> Self {
        Self::data(Vec::new())
    }

    pub fn none() -> Self {
        Self {
            data: Err(io::ErrorKind::TimedOut.into()),
            ..Self::done()
        }
    }

    pub fn stall() -> Self {
        Self {
            data: Err(io::ErrorKind::BrokenPipe.into()),
            ..Self::done()
        }
    }

    pub fn restarted() -> Self {
        Self {
            restarted: true,
            ..Self::done()
        }
    }

    /// Returns a reply where the chip restarted before finishing the request, so the host sees
    /// an error.
    pub fn interrupted() -> Self {
        Self {
            restarted: true,
            ..Self::stall()
        }
    }

    pub fn after(self, delay: Duration) -> Self {
        Self { delay, ..self }
    }
}

#[derive(Debug)]
pub enum Chip {
    Ch555(Ch555),
    Sh68f90a(Sh68f90a),
}

impl Chip {
    pub fn usb_id(&self) -> Option<UsbId> {
        match self {
            Self::Ch555(chip) => chip.usb_id(),
            Self::Sh68f90a(chip) => chip.usb_id(),
        }
    }

    fn power_up(&mut self) {
        match self {
            Self::Ch555(chip) => chip.power_up(),
            Self::Sh68f90a(chip) => chip.power_up(),
        }
    }

    fn request(&mut self, request: &Request, now: Duration) -> Reply {
        match self {
            Self::Ch555(chip) => chip.request(request, now),
            Self::Sh68f90a(chip) => chip.request(request, now),
        }
    }

    fn set_power_failing(&mut self, failing: bool) {
        match self {
            Self::Ch555(chip) => chip.power_failing = failing,
            Self::Sh68f90a(chip) => chip.power_failing = failing,
        }
    }

    pub fn flash(&self) -> &[u8] {
        match self {
            Self::Ch555(chip) => &chip.flash,
            Self::Sh68f90a(chip) => &chip.flash,
        }
    }

    /// Returns the HID channel exposed by the chip in its current mode, if any.
    fn hid_channel(&self) -> Option<HidChannel> {
        match self {
            Self::Ch555(chip) => chip.hid_channel(),
            Self::Sh68f90a(chip) => chip.hid_channel(),
        }
    }

    fn has_bulk(&self) -> bool {
        match self {
            Self::Ch555(chip) => chip.usb_id() == Some(wch::BOOTLOADER_ID),
            Self::Sh68f90a(_) => false,
        }
    }
}

/// When the keyboard loses power, relative to a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Before,
    /// Halfway through an erase or while programming a page.
    During,
    /// After the request is processed, before the reply arrives.
    After,
    /// The request fails before reaching the keyboard, leaving the keyboard connected.
    Stall,
}

struct Board {
    port: String,
    chip: Chip,
    plugged_in: bool,
    detection_time: Duration,
    /// When the computer finishes detecting the device.
    visible_at: Duration,
    /// Increments on each disconnect, invalidating older handles.
    generation: usize,
}

impl Board {
    fn plug_in(&mut self, now: Duration) {
        self.plugged_in = true;
        self.chip.power_up();
        self.restart(now);
    }

    fn unplug(&mut self) {
        self.plugged_in = false;
        self.generation += 1;
    }

    fn restart(&mut self, now: Duration) {
        self.generation += 1;
        self.visible_at = now + self.detection_time;
    }
}

enum Action {
    Unplug(usize),
    PlugIn { board: usize, port: String },
    PressFnEsc(usize),
}

#[derive(Default)]
struct State {
    now: Duration,
    boards: Vec<Board>,
    requests: Vec<Request>,
    fault: Option<(usize, Fault)>,
    schedule: Vec<(Duration, Action)>,
    /// Number of upcoming HID opens that will fail, simulating an OS that isn't ready for a newly
    /// connected device.
    open_failures: usize,
}

impl State {
    fn advance(&mut self, duration: Duration) {
        let end = self.now + duration;
        while let Some(next) = (0..self.schedule.len())
            .min_by_key(|&index| self.schedule[index].0)
            .filter(|&index| self.schedule[index].0 <= end)
        {
            let (at, action) = self.schedule.remove(next);
            self.now = self.now.max(at);
            match action {
                Action::Unplug(board) => self.boards[board].unplug(),
                Action::PlugIn { board, port } => {
                    self.boards[board].port = port;
                    self.boards[board].plug_in(at);
                }
                Action::PressFnEsc(board) => {
                    let Chip::Ch555(chip) = &mut self.boards[board].chip else {
                        panic!("keyboard {board} is not a CH555 keyboard");
                    };
                    chip.jump_to_wch_bootloader();
                    self.boards[board].restart(at);
                }
            }
        }
        self.now = end;
    }

    fn request(
        &mut self,
        board: usize,
        generation: usize,
        request: Request,
        timeout: Duration,
    ) -> io::Result<Vec<u8>> {
        if self.boards[board].generation != generation {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let fault = match self.fault {
            Some((index, fault)) if index == self.requests.len() => Some(fault),
            _ => None,
        };
        self.requests.push(request.clone());
        let now = self.now;
        let chip_board = &mut self.boards[board];
        match fault {
            Some(Fault::Before) => {
                chip_board.unplug();
                return Err(io::ErrorKind::NotConnected.into());
            }
            Some(Fault::Stall) => return Err(io::ErrorKind::BrokenPipe.into()),
            _ => {}
        }
        chip_board
            .chip
            .set_power_failing(fault == Some(Fault::During));
        let reply = chip_board.chip.request(&request, now);
        chip_board.chip.set_power_failing(false);
        if fault.is_some() {
            chip_board.unplug();
            return Err(io::ErrorKind::NotConnected.into());
        }
        if reply.restarted {
            chip_board.restart(now);
        }
        let connection = chip_board.generation;
        let timed_out =
            matches!(&reply.data, Err(error) if error.kind() == io::ErrorKind::TimedOut);
        if timed_out || reply.delay > timeout {
            self.advance(timeout);
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.advance(reply.delay);
        // If the keyboard disconnected while the reply was pending, it never arrives.
        if self.boards[board].generation != connection {
            return Err(io::ErrorKind::NotConnected.into());
        }
        reply.data
    }
}

#[derive(Clone, Default)]
pub struct World(Rc<RefCell<State>>);

impl World {
    pub fn new(chip: Chip) -> Self {
        let world = Self::default();
        world.add("1-1", chip);
        world
    }

    pub fn add(&self, port: &str, chip: Chip) -> usize {
        let mut state = self.0.borrow_mut();
        let mut board = Board {
            port: port.to_owned(),
            chip,
            plugged_in: false,
            detection_time: Duration::from_secs(1),
            visible_at: Duration::ZERO,
            generation: 0,
        };
        board.plug_in(state.now);
        state.advance(board.detection_time);
        state.boards.push(board);
        state.boards.len() - 1
    }

    /// Sets how long the computer takes to detect the first keyboard on each connection.
    pub fn set_detection_time(&self, time: Duration) {
        self.0.borrow_mut().boards[0].detection_time = time;
    }

    /// Unplugs the first keyboard and plugs it back in.
    pub fn replug(&self) {
        let mut state = self.0.borrow_mut();
        let now = state.now;
        state.boards[0].unplug();
        state.boards[0].plug_in(now);
        let time = state.boards[0].detection_time;
        state.advance(time);
    }

    /// Unplugs the first keyboard (if plugged in) and plugs it into `port`.
    pub fn replug_into(&self, port: &str) {
        let mut state = self.0.borrow_mut();
        let now = state.now;
        let board = &mut state.boards[0];
        board.unplug();
        board.port = port.to_owned();
        board.plug_in(now);
        let time = board.detection_time;
        state.advance(time);
    }

    /// Causes the next `count` HID opens to fail with a permission error.
    pub fn fail_opens(&self, count: usize) {
        self.0.borrow_mut().open_failures = count;
    }

    /// Unplugs the first keyboard after 5 seconds and plugs in `plug_in` at `port` 5 seconds later.
    pub fn schedule_replug(&self, plug_in: usize, port: &str) {
        let mut state = self.0.borrow_mut();
        let now = state.now;
        let plug_in = Action::PlugIn {
            board: plug_in,
            port: port.to_owned(),
        };
        state
            .schedule
            .push((now + Duration::from_secs(5), Action::Unplug(0)));
        state
            .schedule
            .push((now + Duration::from_secs(10), plug_in));
    }

    /// Schedules an Fn+Esc press on `board` after `delay`.
    pub fn schedule_fn_esc(&self, board: usize, delay: Duration) {
        let mut state = self.0.borrow_mut();
        let at = state.now + delay;
        state.schedule.push((at, Action::PressFnEsc(board)));
    }

    /// Cuts power at a given request, counted from this call.
    pub fn fail_at(&self, request: usize, fault: Fault) {
        let mut state = self.0.borrow_mut();
        state.requests.clear();
        state.fault = Some((request, fault));
    }

    /// Returns the active fault configured by `fail_at`, if any.
    pub fn fault(&self) -> Option<(usize, Fault)> {
        self.0.borrow().fault
    }

    pub fn clear_fault(&self) {
        self.0.borrow_mut().fault = None;
    }

    pub fn take_requests(&self) -> Vec<Request> {
        std::mem::take(&mut self.0.borrow_mut().requests)
    }

    pub fn chip(&self) -> Ref<'_, Chip> {
        Ref::map(self.0.borrow(), |state| &state.boards[0].chip)
    }

    pub fn ch555(&self) -> RefMut<'_, Ch555> {
        RefMut::map(self.0.borrow_mut(), |state| {
            match &mut state.boards[0].chip {
                Chip::Ch555(chip) => chip,
                Chip::Sh68f90a(_) => panic!("the first keyboard is not a CH555 keyboard"),
            }
        })
    }

    pub fn sh68f90a(&self) -> RefMut<'_, Sh68f90a> {
        RefMut::map(self.0.borrow_mut(), |state| {
            match &mut state.boards[0].chip {
                Chip::Sh68f90a(chip) => chip,
                Chip::Ch555(_) => panic!("the first keyboard is not an SH68F90A keyboard"),
            }
        })
    }

    pub fn flash(&self) -> Vec<u8> {
        self.chip().flash().to_vec()
    }

    pub fn flash_of(&self, board: usize) -> Vec<u8> {
        self.0.borrow().boards[board].chip.flash().to_vec()
    }

    pub fn usb_id(&self) -> Option<UsbId> {
        self.chip().usb_id()
    }

    /// Presses Fn+Esc, which starts the WCH bootloader from QMK.
    pub fn press_fn_esc(&self) {
        self.ch555().jump_to_wch_bootloader();
        let mut state = self.0.borrow_mut();
        let now = state.now;
        state.boards[0].restart(now);
        let time = state.boards[0].detection_time;
        state.advance(time);
    }

    fn open(&self, device: &UsbDevice) -> io::Result<Handle> {
        let state = self.0.borrow();
        let board = state
            .boards
            .iter()
            .position(|board| {
                is_visible(board, state.now)
                    && board.port == device.port
                    && board.chip.usb_id() == Some(device.id)
            })
            .ok_or(io::ErrorKind::NotFound)?;
        Ok(Handle {
            world: self.clone(),
            board,
            generation: state.boards[board].generation,
        })
    }
}

fn no_interface() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        "the keyboard does not have the expected interface",
    )
}

fn is_visible(board: &Board, now: Duration) -> bool {
    board.plugged_in && board.visible_at <= now
}

impl Host for World {
    fn devices(&mut self) -> Vec<UsbDevice> {
        let state = self.0.borrow();
        state
            .boards
            .iter()
            .filter(|board| is_visible(board, state.now))
            .filter_map(|board| {
                Some(UsbDevice {
                    id: board.chip.usb_id()?,
                    port: board.port.clone(),
                })
            })
            .collect()
    }

    fn open_hid(
        &mut self,
        device: &UsbDevice,
        channel: HidChannel,
    ) -> io::Result<Box<dyn HidDevice>> {
        let mut state = self.0.borrow_mut();
        if state.open_failures > 0 {
            state.open_failures -= 1;
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        drop(state);
        let handle = self.open(device)?;
        if self.0.borrow().boards[handle.board].chip.hid_channel() != Some(channel) {
            return Err(no_interface());
        }
        Ok(Box::new(handle))
    }

    fn open_bulk(&mut self, device: &UsbDevice) -> io::Result<Box<dyn BulkDevice>> {
        let handle = self.open(device)?;
        if !self.0.borrow().boards[handle.board].chip.has_bulk() {
            return Err(no_interface());
        }
        Ok(Box::new(handle))
    }

    fn now(&self) -> Duration {
        self.0.borrow().now
    }

    fn sleep(&mut self, duration: Duration) {
        self.0.borrow_mut().advance(duration);
    }
}

struct Handle {
    world: World,
    board: usize,
    generation: usize,
}

/// Timeout for control transfers on Linux.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);

impl Handle {
    fn request(&self, request: Request, timeout: Duration) -> io::Result<Vec<u8>> {
        let mut state = self.world.0.borrow_mut();
        state.request(self.board, self.generation, request, timeout)
    }
}

impl HidDevice for Handle {
    fn write(&mut self, report: &[u8]) -> io::Result<()> {
        self.request(Request::Write(report.to_vec()), CONTROL_TIMEOUT)?;
        Ok(())
    }

    fn read(&mut self, timeout: Duration) -> io::Result<Vec<u8>> {
        self.request(Request::Read, timeout)
    }

    fn set_feature(&mut self, report: &[u8]) -> io::Result<()> {
        self.request(Request::SetFeature(report.to_vec()), CONTROL_TIMEOUT)?;
        Ok(())
    }

    fn get_feature(&mut self, report_id: u8, len: usize) -> io::Result<Vec<u8>> {
        self.request(Request::GetFeature { report_id, len }, CONTROL_TIMEOUT)
    }
}

impl BulkDevice for Handle {
    fn write(&mut self, packet: &[u8], timeout: Duration) -> io::Result<()> {
        assert!(packet.len() <= 64, "a bulk packet holds at most 64 bytes");
        self.request(Request::BulkWrite(packet.to_vec()), timeout)?;
        Ok(())
    }

    fn read(&mut self, timeout: Duration) -> io::Result<Vec<u8>> {
        self.request(Request::BulkRead, timeout)
    }
}

/// Programs flash. Erased flash reads as 0. Fails the test if a non-zero byte is overwritten with a
/// different value without being erased first.
fn program(flash: &mut [u8], address: usize, data: &[u8], power_failing: bool) {
    let len = if power_failing {
        data.len() / 2
    } else {
        data.len()
    };
    for (index, (cell, &byte)) in flash[address..].iter_mut().zip(&data[..len]).enumerate() {
        assert!(
            *cell == 0 || *cell == byte,
            "0x{:04X} was not erased",
            address + index
        );
        *cell = byte;
    }
}
