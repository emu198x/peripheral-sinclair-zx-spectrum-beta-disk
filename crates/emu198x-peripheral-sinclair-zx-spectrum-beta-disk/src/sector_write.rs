//! The timing of a Write Sector command.
//!
//! The byte counts come from the Write Sector text and flowchart of the
//! Western Digital *WD177X-00* data sheet. No Western Digital FD1793 data sheet
//! was available. The Fujitsu *MB8876A/MB8877A* data sheet, for a part it calls
//! upward compatible with the FD1793, gives the same command and status bits.
//!
//! A TRD image holds sectors but not where they sit on the track, so this
//! assumes the layout that TR-DOS 5.03's own FORMAT writes: 378 bytes a sector,
//! in the order 1, 9, 2, 10 and so on, starting at the index hole.

use crate::{INDEX_PULSE_TSTATES, SECTOR_SIZE, SECTORS_PER_TRACK, TSTATES_PER_REVOLUTION};

/// A double-density track holds 6,250 bytes: 250 kbit/s for 200 ms.
pub(crate) const TSTATES_PER_BYTE: u32 = TSTATES_PER_REVOLUTION / 6_250;
/// The index hole reaches the head as the pulse starts.
const INDEX_EDGE: u32 = TSTATES_PER_REVOLUTION - INDEX_PULSE_TSTATES;
/// TR-DOS FORMAT: 10 gap, 12 sync, 10 ID field, 22 gap, 12 sync, 4 mark,
/// 256 data, 2 CRC and 50 gap bytes.
const FORMATTED_SECTOR_BYTES: u32 = 378;
/// The gap and sync before a sector's ID address mark.
const BYTES_BEFORE_ID: u32 = 22;
/// The ID field: three `$A1`, `$FE`, track, side, sector, length and CRC.
const ID_BYTES: u32 = 10;
/// From the ID field's CRC to the first request.
const BYTES_TO_REQUEST: u32 = 2;
/// From the first request to the check that the host has answered it.
const BYTES_TO_ANSWER: u32 = 9;
/// From that check to the first data byte: 11 more gap bytes, 12 of zeros, and
/// the data mark's 4.
const BYTES_TO_DATA: u32 = 11 + 12 + 4;
/// The last data byte, its 2 CRC bytes, and one `$FF`.
const BYTES_TO_END: u32 = 4;
/// The search for a sector ends when this many index holes have passed.
const SEARCH_INDEX_HOLES: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum Step {
    /// The sector's ID field is on its way to the head.
    Find,
    /// No such sector: the search is running out.
    Missing,
    /// The first byte has been asked for.
    AwaitFirst,
    /// This data byte goes on the disk next.
    Data(u16),
    /// The data is written, and its CRC follows.
    Finish,
}

/// A Write Sector command under way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct SectorWrite {
    pub(crate) step: Step,
    /// T-states until `step` takes effect.
    pub(crate) wait: u32,
    /// Go on to the next sector afterwards.
    pub(crate) multiple: bool,
    /// The drive and image offset the head is over, once the sector is found.
    pub(crate) drive: u8,
    pub(crate) offset: u32,
}

impl SectorWrite {
    /// Look for `sector`, at `offset` in the drive's image, or for a sector
    /// that is not there.
    pub(crate) fn search(
        sector: u8,
        offset: Option<usize>,
        drive: u8,
        multiple: bool,
        rotation: u32,
    ) -> Self {
        let found = offset.and_then(|offset| u32::try_from(offset).ok());
        let (step, wait) = match found {
            Some(_) => (Step::Find, tstates_to_request(sector, rotation)),
            None => (Step::Missing, tstates_to_give_up(rotation)),
        };
        Self {
            step,
            wait,
            multiple,
            drive,
            offset: found.unwrap_or(0),
        }
    }

    /// Move on to `step`, `bytes` byte times from now.
    pub(crate) fn then(mut self, step: Step, bytes: u32) -> Self {
        self.step = step;
        self.wait = bytes * TSTATES_PER_BYTE;
        self
    }

    pub(crate) fn await_first(self) -> Self {
        self.then(Step::AwaitFirst, BYTES_TO_ANSWER)
    }

    pub(crate) fn first_byte(self) -> Self {
        self.then(Step::Data(0), BYTES_TO_DATA)
    }

    /// After byte `index`: the next byte, or the end of the sector.
    pub(crate) fn after_byte(self, index: u16) -> Self {
        if usize::from(index) + 1 < SECTOR_SIZE {
            self.then(Step::Data(index + 1), 1)
        } else {
            self.then(Step::Finish, BYTES_TO_END)
        }
    }

    /// Whether a saved write could have come from this crate.
    pub(crate) fn is_sound(&self) -> bool {
        let in_sector = match self.step {
            Step::Data(index) => usize::from(index) < SECTOR_SIZE,
            _ => true,
        };
        in_sector && (1..=SEARCH_INDEX_HOLES * TSTATES_PER_REVOLUTION).contains(&self.wait)
    }
}

/// T-states until the controller, having read all of `sector`'s ID field, asks
/// for the first byte.
fn tstates_to_request(sector: u8, rotation: u32) -> u32 {
    let sector = u32::from(sector) - 1;
    let half = SECTORS_PER_TRACK as u32 / 2;
    let place = if sector < half {
        sector * 2
    } else {
        (sector - half) * 2 + 1
    };
    let id = INDEX_EDGE + (place * FORMATTED_SECTOR_BYTES + BYTES_BEFORE_ID) * TSTATES_PER_BYTE;
    tstates_until(id % TSTATES_PER_REVOLUTION, rotation)
        + (ID_BYTES + BYTES_TO_REQUEST) * TSTATES_PER_BYTE
}

fn tstates_to_give_up(rotation: u32) -> u32 {
    // A hole that is at the head already does not count.
    let next = match tstates_until(INDEX_EDGE, rotation) {
        0 => TSTATES_PER_REVOLUTION,
        wait => wait,
    };
    next + (SEARCH_INDEX_HOLES - 1) * TSTATES_PER_REVOLUTION
}

fn tstates_until(position: u32, rotation: u32) -> u32 {
    (position + TSTATES_PER_REVOLUTION - rotation) % TSTATES_PER_REVOLUTION
}
