// SPDX-License-Identifier: GPL-3.0-or-later

//! Runs the protocols against simulated keyboards.

mod ch555;
mod ch555_settings;
mod image_checks;
mod images;
mod operation;
mod release;
mod settings_record;
mod sh68f90a;
mod sim;

use flash_core::image::ch555::PAGE;
use flash_core::protocol::{evision, sinowealth, wch};
use flash_core::{Error, Event, Host, KeyboardState, UsbId};

use sim::{Fault, World};

fn on_replug(world: &World) -> impl FnMut(Event) + use<> {
    let world = world.clone();
    move |event| {
        if event == Event::Replug {
            world.schedule_replug(0, "1-1");
        }
    }
}

/// Pulls the cable at each request of an operation, plugs the keyboard back in, and retries.
/// The keyboard must be in the state reported by the error, and the retry must succeed.
fn pull_the_cable_at_every_request(
    new_world: &dyn Fn() -> World,
    operation: &dyn Fn(&World) -> Result<(), Error>,
    retry: &dyn Fn(&World) -> Result<(), Error>,
    expected: &dyn Fn(&World),
) {
    pull_the_cable_at_some_requests(new_world, operation, retry, expected, 1);
}

/// Like `pull_the_cable_at_every_request`, but faults only the first eight requests, the last eight
/// requests, and every `step`th request between them.
fn pull_the_cable_at_some_requests(
    new_world: &dyn Fn() -> World,
    operation: &dyn Fn(&World) -> Result<(), Error>,
    retry: &dyn Fn(&World) -> Result<(), Error>,
    expected: &dyn Fn(&World),
    step: usize,
) {
    let world = new_world();
    world.replug();
    let starts_as = world.usb_id();

    let world = new_world();
    operation(&world).unwrap();
    expected(&world);
    let done = world.flash();
    let firmware = world.usb_id();
    let requests = world.take_requests();
    let is_bootloader = |id: Option<UsbId>| {
        [
            wch::BOOTLOADER_ID,
            evision::BOOTLOADER_ID,
            sinowealth::BOOTLOADER_ID,
        ]
        .map(Some)
        .contains(&id)
    };

    for fault in [Fault::Before, Fault::During, Fault::After] {
        for (index, request) in requests.iter().enumerate() {
            if !(index < 8 || index + 8 >= requests.len() || index % step == 0) {
                continue;
            }
            let at = || format!("{fault:?} request {index}: {request:02X?}");
            let world = new_world();
            let before = world.flash();
            world.fail_at(index, fault);
            let result = operation(&world);
            world.clear_fault();

            let state = match &result {
                Ok(()) => KeyboardState::Written,
                Err(error) => error.keyboard,
            };
            match state {
                KeyboardState::Unchanged | KeyboardState::AlreadyInBootloader => {
                    assert!(world.flash() == before, "{}", at());
                }
                // Everything after the first page already matches the finished image.
                KeyboardState::FirstPageIncomplete => {
                    assert!(world.flash()[PAGE..] == done[PAGE..], "{}", at());
                }
                KeyboardState::Written => expected(&world),
                KeyboardState::Started => assert_eq!(world.usb_id(), firmware, "{}", at()),
                KeyboardState::NeedsFlash | KeyboardState::Unconfirmed => {}
            }

            world.replug();
            let id = world.usb_id();
            if fault == Fault::During && id.is_none() {
                // The keyboard can only be lost while the first page is being written.
                assert_eq!(state, KeyboardState::FirstPageIncomplete, "{}", at());
                continue;
            }
            match state {
                KeyboardState::Unchanged => assert_eq!(id, starts_as, "{}", at()),
                // The erase request may never have reached the keyboard, leaving the original
                // firmware intact.
                KeyboardState::NeedsFlash => assert!(
                    is_bootloader(id) || id == starts_as && world.flash() == before,
                    "{}: {id:?}",
                    at()
                ),
                KeyboardState::Unconfirmed => assert!(
                    is_bootloader(id) || id == firmware && world.flash() == done,
                    "{}: {id:?}",
                    at()
                ),
                _ => assert!(id.is_some(), "{}", at()),
            }
            if state != KeyboardState::Written {
                retry(&world).unwrap_or_else(|error| panic!("{}: {error}", at()));
            }
            expected(&world);
        }
    }
}

/// Samples cable disconnects during backup using the same pattern as
/// `pull_the_cable_at_some_requests`, verifying that flash stays unchanged and the completed backup
/// matches an uninterrupted run.
fn pull_the_cable_during_backups(new_world: &dyn Fn() -> World, step: usize) {
    let world = new_world();
    let flash = world.flash();
    world.replug();
    let starts_as = world.usb_id();
    let reference = flash_core::operation::back_up(&mut new_world(), &mut |_| {})
        .unwrap()
        .flash;
    let back_up = |world: &World| {
        let backup = flash_core::operation::back_up(&mut world.clone(), &mut |_| {})?;
        assert!(backup.flash == reference);
        // A keyboard that lost power after the reads will not have restarted and needs a replug.
        assert_eq!(backup.restarted, !world.clone().devices().is_empty());
        Ok(())
    };
    let expected = |world: &World| {
        assert!(world.flash() == flash);
        world.replug();
        assert_eq!(world.usb_id(), starts_as);
    };
    pull_the_cable_at_some_requests(new_world, &back_up, &back_up, &expected, step);
}
