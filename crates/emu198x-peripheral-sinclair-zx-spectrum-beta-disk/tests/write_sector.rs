//! Write Sector, as a program on the machine sees it.
//!
//! The byte counts and status bits are those of the Write Sector text and
//! flowchart in the Western Digital *WD177X-00* data sheet. The sector order is
//! the one TR-DOS 5.03's FORMAT writes.

use emu198x_bus_sinclair_zx_spectrum::Peripheral;
use emu198x_peripheral_sinclair_zx_spectrum_beta_disk::BetaDisk;

const DISK_SIZE: usize = 80 * 2 * 16 * 256;
const BYTE: u32 = 112;
const REVOLUTION: u32 = 700_000;
const INDEX_EDGE: u32 = 693_000;

const BUSY: u8 = 0x01;
const DRQ: u8 = 0x02;
const LOST_DATA: u8 = 0x04;
const NOT_FOUND: u8 = 0x10;
const PROTECTED: u8 = 0x40;
const NOT_READY: u8 = 0x80;

/// A disk of `$E5`, writable, with the head over track 0 and side 0.
fn interface() -> BetaDisk {
    let mut beta = BetaDisk::new();
    beta.insert_disk_with_writable(0, vec![0xe5; DISK_SIZE], true);
    beta.write(0xff, 0x3c);
    beta
}

fn lines(beta: &mut BetaDisk) -> (bool, bool) {
    let system = beta.read(0xff);
    (system & 0x80 != 0, system & 0x40 != 0)
}

/// T-states until the interface wants a byte or ends the command.
fn wait(beta: &mut BetaDisk) -> u32 {
    for elapsed in 0..7 * REVOLUTION {
        if lines(beta) != (false, false) {
            return elapsed;
        }
        beta.tick_tstate();
    }
    panic!("the command never ended");
}

fn byte(sector: usize, index: usize) -> u8 {
    (sector * 31 + index) as u8
}

/// Send bytes as they are asked for, until `count` are sent or the command ends.
fn send(beta: &mut BetaDisk, sector: usize, count: usize) -> usize {
    for index in 0..count {
        wait(beta);
        if lines(beta).0 {
            return index;
        }
        beta.write(0x7f, byte(sector, index));
    }
    count
}

fn sector(beta: &BetaDisk, index: usize) -> &[u8] {
    &beta.disk(0).expect("a disk")[index * 256..][..256]
}

fn pattern(sector: usize) -> Vec<u8> {
    (0..256).map(|index| byte(sector, index)).collect()
}

#[test]
fn a_sector_goes_to_its_place_and_nowhere_else() {
    let mut beta = interface();
    beta.write(0x7f, 3);
    beta.write(0x1f, 0x18);
    // Track 3, side 1, sector 7.
    beta.write(0xff, 0x2c);
    beta.write(0x5f, 7);
    beta.write(0x1f, 0xa0);
    assert_eq!(beta.read(0x1f), BUSY);
    assert_eq!(send(&mut beta, 1, 256), 256);
    wait(&mut beta);
    assert_eq!(lines(&mut beta), (true, false));
    assert_eq!(beta.read(0x1f), 0);
    assert_eq!(lines(&mut beta), (false, false), "reading status clears it");

    let place = 7 * 16 + 6;
    assert_eq!(sector(&beta, place), pattern(1));
    let changed = (0..DISK_SIZE / 256).filter(|&index| sector(&beta, index) != [0xe5; 256]);
    assert_eq!(changed.collect::<Vec<_>>(), [place]);

    // And it reads back through the same port.
    beta.write(0x1f, 0x80);
    let read: Vec<u8> = (0..256).map(|_| beta.read(0x7f)).collect();
    assert_eq!(read, pattern(1));
}

#[test]
fn requests_follow_the_track_under_the_head() {
    // Sector 9 is second on the track. Its ID field ends 32 bytes into it.
    let mut beta = interface();
    assert!(beta.restore_index_phase(INDEX_EDGE));
    beta.write(0x5f, 9);
    beta.write(0x1f, 0xa0);
    assert_eq!(wait(&mut beta), (378 + 32 + 2) * BYTE);
    assert_eq!(beta.read(0x1f), BUSY | DRQ);
    beta.write(0x7f, 1);
    assert_eq!(beta.read(0x1f), BUSY);
    // The gap, the sync zeros and the data mark come before the first byte.
    assert_eq!(wait(&mut beta), (9 + 11 + 12 + 4) * BYTE);
    for _ in 1..255 {
        beta.write(0x7f, 1);
        let gap = wait(&mut beta);
        assert_eq!(gap, BYTE);
    }
    // The last byte waits its turn, then goes out with its CRC and one $FF.
    beta.write(0x7f, 1);
    assert_eq!(wait(&mut beta), BYTE + 4 * BYTE);
    assert_eq!(lines(&mut beta), (true, false));
}

#[test]
fn a_sector_that_has_just_passed_comes_round_again() {
    let mut beta = interface();
    let id_start = INDEX_EDGE + 22 * BYTE;
    assert!(beta.restore_index_phase(id_start + 1));
    beta.write(0x1f, 0xa0);
    assert_eq!(wait(&mut beta), REVOLUTION - 1 + 12 * BYTE);
}

#[test]
fn an_unanswered_first_request_writes_nothing() {
    let mut beta = interface();
    beta.write(0x1f, 0xa0);
    wait(&mut beta);
    for _ in 0..9 * BYTE {
        assert!(!lines(&mut beta).0);
        beta.tick_tstate();
    }
    assert_eq!(lines(&mut beta), (true, false));
    assert_eq!(beta.read(0x1f), LOST_DATA);
    assert_eq!(sector(&beta, 0), [0xe5; 256]);
}

#[test]
fn a_late_byte_goes_on_the_disk_as_zero() {
    let mut beta = interface();
    beta.write(0x1f, 0xa0);
    assert_eq!(send(&mut beta, 2, 10), 10);
    wait(&mut beta);
    for _ in 0..BYTE {
        beta.tick_tstate();
    }
    assert_eq!(beta.read(0x1f), BUSY | DRQ | LOST_DATA);
    for index in 11..256 {
        wait(&mut beta);
        beta.write(0x7f, byte(2, index));
    }
    wait(&mut beta);
    assert_eq!(lines(&mut beta), (true, false));
    assert_eq!(beta.read(0x1f), LOST_DATA);
    let mut expected = pattern(2);
    expected[10] = 0;
    assert_eq!(sector(&beta, 0), expected);
}

#[test]
fn several_sectors_are_written_until_none_is_left() {
    let mut beta = interface();
    beta.write(0x5f, 15);
    beta.write(0x1f, 0xb0);
    assert_eq!(send(&mut beta, 14, 256), 256);
    assert_eq!(send(&mut beta, 15, 256), 256);
    // There is no sector 17, so the search runs through five index holes.
    let mut beta_end = beta.clone();
    let elapsed = wait(&mut beta_end);
    assert!((4 * REVOLUTION..=5 * REVOLUTION + 5 * BYTE).contains(&elapsed));
    assert_eq!(beta_end.read(0x1f), NOT_FOUND);
    assert_eq!(beta_end.read(0x5f), 17);
    assert_eq!(sector(&beta_end, 14), pattern(14));
    assert_eq!(sector(&beta_end, 15), pattern(15));
    assert_eq!(sector(&beta_end, 16), [0xe5; 256]);

    // Force Interrupt is how a program usually stops it.
    beta.write(0x1f, 0xd0);
    assert_eq!(beta.read(0x1f) & (BUSY | DRQ), 0);
    for _ in 0..6 * REVOLUTION {
        beta.tick_tstate();
    }
    assert_eq!(lines(&mut beta), (false, false));
}

#[test]
fn a_missing_sector_is_not_found_after_five_index_holes() {
    for bad in [0, 17] {
        let mut beta = interface();
        assert!(beta.restore_index_phase(INDEX_EDGE - 1));
        beta.write(0x5f, bad);
        beta.write(0x1f, 0xa0);
        assert_eq!(beta.read(0x1f), BUSY);
        assert_eq!(wait(&mut beta), 1 + 4 * REVOLUTION);
        assert_eq!(beta.read(0x1f), NOT_FOUND);
        assert_eq!(beta.disk(0), Some(&[0xe5; DISK_SIZE][..]));
    }
}

#[test]
fn a_protected_disk_and_an_empty_drive_refuse_at_once() {
    let mut beta = BetaDisk::new();
    beta.insert_disk(0, vec![0xe5; DISK_SIZE]);
    assert!(!beta.is_disk_writable(0));
    beta.write(0x1f, 0xa0);
    assert_eq!(lines(&mut beta), (true, false));
    assert_eq!(beta.read(0x1f), PROTECTED);
    beta.write(0x7f, 1);
    assert_eq!(beta.disk(0), Some(&[0xe5; DISK_SIZE][..]));

    beta.eject_disk(0);
    beta.write(0x1f, 0xa0);
    assert_eq!(lines(&mut beta), (true, false));
    assert_eq!(beta.read(0x1f), NOT_READY);
}

#[test]
fn protection_belongs_to_the_disk_and_outlasts_a_reset() {
    let mut beta = interface();
    beta.insert_disk(1, vec![0; DISK_SIZE]);
    beta.reset();
    assert!(beta.is_disk_writable(0));
    assert!(!beta.is_disk_writable(1));
    beta.insert_disk(0, vec![0; DISK_SIZE]);
    assert!(!beta.is_disk_writable(0));
    assert!(!beta.is_disk_writable(4));
}

#[test]
fn stopping_part_way_leaves_the_bytes_already_written() {
    for eject in [false, true] {
        let mut beta = interface();
        beta.write(0x1f, 0xa0);
        assert_eq!(send(&mut beta, 5, 20), 20);
        wait(&mut beta);
        if eject {
            beta.eject_disk(0);
            assert_eq!(lines(&mut beta), (true, false));
            assert_eq!(beta.read(0x1f), NOT_READY);
            continue;
        }
        beta.write(0x1f, 0xd0);
        for _ in 0..REVOLUTION {
            beta.tick_tstate();
        }
        assert_eq!(sector(&beta, 0)[..20], pattern(5)[..20]);
        assert_eq!(sector(&beta, 0)[20..], [0xe5; 236]);
        assert_eq!(beta.read(0x1f), 0);
    }
}

#[test]
fn a_saved_write_must_fit_the_disks() {
    let mut beta = interface();
    beta.write(0x1f, 0xa0);
    assert_eq!(send(&mut beta, 9, 100), 100);
    let state = beta.write_state();
    assert!(beta.restore_write_state(state));

    let mut other = BetaDisk::new();
    assert!(!other.restore_write_state(state), "no disk to write");
    other.insert_disk_with_writable(0, vec![0; 100], true);
    assert!(!other.restore_write_state(state), "too short a disk");
    assert_ne!(other.write_state(), state);
    assert!(other.is_disk_writable(0), "nothing changed");
    other.insert_disk(0, vec![0; DISK_SIZE]);
    assert!(
        other.restore_write_state(state),
        "the state says it is writable"
    );
    assert!(other.is_disk_writable(0));
}
