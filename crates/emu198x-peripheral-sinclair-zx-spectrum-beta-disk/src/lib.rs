/// Beta 128 disk interface — the standard floppy disk system for
/// Pentagon, Scorpion, and other Eastern European Spectrum clones.
///
/// Provides:
/// 1. Magic ROM paging: M1 fetch in $3D00-$3DFF pages in TR-DOS ROM.
///    M1 fetch in RAM ($4000+) pages it back out.
/// 2. WD1793 floppy disk controller with TRD image support.
/// 3. System register at port $FF (drive select, side, etc.).
///
/// Integrates with each host machine through the `Peripheral` trait
/// from `emu198x-bus-sinclair-zx-spectrum`. `claims_port`, `read`,
/// `write`, and `on_m1` are trait methods, so Pentagon and Scorpion
/// (and any other host that wires in a Beta disk) drive the interface
/// uniformly.
use emu198x_bus_sinclair_zx_spectrum::Peripheral;

mod sector_write;
use sector_write::{SectorWrite, Step};

/// TRD disk geometry.
const SECTORS_PER_TRACK: usize = 16;
const SECTOR_SIZE: usize = 256;
const SIDES: usize = 2;
const TRACKS_PER_SIDE: usize = 80;
const TRACK_SIZE: usize = SECTORS_PER_TRACK * SECTOR_SIZE; // 4096
#[cfg(test)]
const DISK_SIZE: usize = TRACKS_PER_SIDE * SIDES * TRACK_SIZE; // 655,360

/// WD1793 command types.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
enum CmdType {
    None,
    Restore,
    Seek,
    Step,
    ReadSector,
    WriteSector,
    ReadAddress,
    ForceInterrupt,
}

/// WD1793 status bits.
const ST_BUSY: u8 = 0x01;
const ST_DRQ: u8 = 0x02;
const ST_INDEX: u8 = 0x02; // Type I only
// Technology Research Beta 128 manual, §1.1: the disk rotates at 300 RPM.
const TSTATES_PER_REVOLUTION: u32 = 3_500_000 / 5;
// Approximate the index hole with a 2 ms active interval.
const INDEX_PULSE_TSTATES: u32 = 7_000;
const ST_LOST_DATA: u8 = 0x04; // Type II/III
const ST_RECORD_NOT_FOUND: u8 = 0x10; // Same bit, different meaning for type II/III
const ST_WRITE_PROTECT: u8 = 0x40;
const ST_NOT_READY: u8 = 0x80;
const ST_TRACK_0: u8 = 0x04; // Type I only

/// The part of the interface that writing adds: which disks may be written, and
/// a Write Sector command under way. The enclosing machine saves it beside the
/// [`BetaDisk`], whose own serialized form leaves it out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BetaWriteState {
    writable: [bool; 4],
    sector: Option<SectorWrite>,
}

/// Beta disk interface state.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct BetaDisk {
    /// Is the TR-DOS ROM currently paged in at $0000-$3FFF?
    pub trdos_paged: bool,

    // WD1793 registers
    status: u8,
    track: u8,
    sector: u8,
    data: u8,
    command: CmdType,

    // System register (port $FF)
    system: u8,

    /// Current side (0 or 1), from system register.
    side: u8,
    /// Current drive (0-3), from system register.
    drive: u8,

    // Sector read/write buffer
    sector_buf: Vec<u8>,
    buf_pos: usize,

    /// INTRQ flag (directly readable via system register bit 7).
    intrq: bool,
    /// DRQ flag.
    drq: bool,

    /// Disk images: up to 4 drives, each optionally loaded.
    /// TRD format: raw sector data, 655,360 bytes.
    disks: [Option<Vec<u8>>; 4],
    // The enclosing machine snapshot versions this phase separately.
    #[serde(skip)]
    rotation: u32,
    // Saved separately too, so that older saves keep their layout.
    #[serde(skip)]
    writing: BetaWriteState,
}

impl BetaDisk {
    pub fn new() -> Self {
        Self {
            trdos_paged: false,
            status: 0,
            track: 0,
            sector: 1,
            data: 0,
            command: CmdType::None,
            system: 0,
            side: 0,
            drive: 0,
            sector_buf: vec![0u8; SECTOR_SIZE],
            buf_pos: 0,
            intrq: false,
            drq: false,
            disks: [None, None, None, None],
            rotation: 0,
            writing: BetaWriteState::default(),
        }
    }

    /// Advance the drive index clock by one 3.5 MHz host T-state.
    pub fn tick_tstate(&mut self) {
        self.rotation += 1;
        if self.rotation == TSTATES_PER_REVOLUTION {
            self.rotation = 0;
        }
        if let Some(write) = &mut self.writing.sector {
            write.wait -= 1;
            if write.wait == 0 {
                let write = *write;
                self.advance_write(write);
            }
        }
    }

    /// Carry out the step whose time has come.
    fn advance_write(&mut self, write: SectorWrite) {
        self.writing.sector = match write.step {
            Step::Find => {
                self.request_byte();
                Some(write.await_first())
            }
            Step::Missing => {
                self.end_write(ST_RECORD_NOT_FOUND);
                None
            }
            Step::AwaitFirst if self.drq => {
                self.end_write(ST_LOST_DATA);
                None
            }
            Step::AwaitFirst => Some(write.first_byte()),
            Step::Data(index) => {
                // A byte that did not come in time goes on the disk as zero.
                let byte = if self.drq {
                    self.status |= ST_LOST_DATA;
                    0
                } else {
                    self.data
                };
                let at = write.offset as usize + usize::from(index);
                if let Some(cell) = self.disks[usize::from(write.drive)]
                    .as_mut()
                    .and_then(|disk| disk.get_mut(at))
                {
                    *cell = byte;
                }
                if usize::from(index) + 1 < SECTOR_SIZE {
                    self.request_byte();
                } else {
                    self.drq = false;
                    self.status &= !ST_DRQ;
                }
                Some(write.after_byte(index))
            }
            Step::Finish if write.multiple => {
                self.sector = self.sector.wrapping_add(1);
                Some(self.search_for_sector(true))
            }
            Step::Finish => {
                self.end_write(0);
                None
            }
        };
    }

    fn request_byte(&mut self) {
        self.drq = true;
        self.status |= ST_DRQ;
    }

    /// End a write, adding `error` to its status.
    fn end_write(&mut self, error: u8) {
        self.drq = false;
        self.status = (self.status & !(ST_BUSY | ST_DRQ)) | error;
        self.intrq = true;
    }

    fn search_for_sector(&self, multiple: bool) -> SectorWrite {
        let length = self.disks[usize::from(self.drive)]
            .as_ref()
            .map_or(0, Vec::len);
        let offset = self
            .sector_offset()
            .filter(|offset| offset + SECTOR_SIZE <= length);
        SectorWrite::search(self.sector, offset, self.drive, multiple, self.rotation)
    }

    /// The state that writing adds, for the enclosing machine's versioned
    /// snapshots.
    #[must_use]
    pub fn write_state(&self) -> BetaWriteState {
        self.writing
    }

    /// Restore a saved write state, once the rest of the interface is back.
    /// Returns false, changing nothing, for a state that does not fit the
    /// disks in the drives.
    pub fn restore_write_state(&mut self, state: BetaWriteState) -> bool {
        let writable_disks_exist = state
            .writable
            .iter()
            .zip(&self.disks)
            .all(|(&writable, disk)| !writable || disk.is_some());
        let write_fits = state.sector.is_none_or(|write| {
            let drive = usize::from(write.drive);
            write.is_sound()
                && state.writable.get(drive) == Some(&true)
                && self.disks[drive]
                    .as_ref()
                    .is_some_and(|disk| write.offset as usize + SECTOR_SIZE <= disk.len())
        });
        if !writable_disks_exist || !write_fits {
            return false;
        }
        self.writing = state;
        true
    }

    /// Phase for the enclosing machine's versioned snapshots.
    #[must_use]
    pub fn index_phase(&self) -> u32 {
        self.rotation
    }

    /// Restore a saved phase. Returns false for a phase outside a revolution.
    pub fn restore_index_phase(&mut self, phase: u32) -> bool {
        if phase >= TSTATES_PER_REVOLUTION {
            return false;
        }
        self.rotation = phase;
        true
    }

    /// Reset the controller and ROM latch while retaining inserted disks.
    pub fn reset(&mut self) {
        let disks = std::mem::take(&mut self.disks);
        let writable = self.writing.writable;
        *self = Self::new();
        self.disks = disks;
        self.writing.writable = writable;
    }

    /// Return whether a disk is mounted in the given drive.
    #[must_use]
    pub fn has_disk(&self, drive: usize) -> bool {
        self.disks.get(drive).is_some_and(Option::is_some)
    }

    /// Load a write-protected TRD disk image into a drive (0-3).
    pub fn insert_disk(&mut self, drive: usize, data: Vec<u8>) {
        self.insert_disk_with_writable(drive, data, false);
    }

    /// Load a TRD disk image into a drive (0-3), write-protected unless
    /// `writable`. Writes change this copy only: read it back with
    /// [`disk`](Self::disk).
    pub fn insert_disk_with_writable(&mut self, drive: usize, data: Vec<u8>, writable: bool) {
        if drive < self.disks.len() {
            self.eject_disk(drive);
            self.disks[drive] = Some(data);
            self.writing.writable[drive] = writable;
        }
    }

    /// The TRD image in a drive, with everything written to it so far.
    #[must_use]
    pub fn disk(&self, drive: usize) -> Option<&[u8]> {
        self.disks.get(drive)?.as_deref()
    }

    /// Whether the drive holds a disk that may be written.
    #[must_use]
    pub fn is_disk_writable(&self, drive: usize) -> bool {
        self.writing.writable.get(drive) == Some(&true)
    }

    /// Remove a disk from a drive.
    pub fn eject_disk(&mut self, drive: usize) {
        if let Some(disk) = self.disks.get_mut(drive) {
            *disk = None;
            self.writing.writable[drive] = false;
            if self
                .writing
                .sector
                .is_some_and(|write| usize::from(write.drive) == drive)
            {
                // Losing READY ends the command.
                self.writing.sector = None;
                self.end_write(0);
            } else if drive == usize::from(self.drive) && self.drq {
                self.drq = false;
                self.intrq = true;
                self.status = ST_RECORD_NOT_FOUND;
            }
        }
    }

    /// Is a disk inserted in the current drive?
    fn disk_ready(&self) -> bool {
        self.disks[self.drive as usize].is_some()
    }

    /// Read a sector from the current disk.
    fn read_sector_data(&self) -> Option<Vec<u8>> {
        let disk = self.disks[self.drive as usize].as_ref()?;
        let offset = self.sector_offset()?;
        if offset + SECTOR_SIZE <= disk.len() {
            Some(disk[offset..offset + SECTOR_SIZE].to_vec())
        } else {
            None
        }
    }

    /// Compute the byte offset for the current track/side/sector.
    fn sector_offset(&self) -> Option<usize> {
        let track = self.track as usize;
        let sector = (self.sector as usize).wrapping_sub(1); // Sectors are 1-based in TR-DOS
        let side = self.side as usize;

        if track >= TRACKS_PER_SIDE || sector >= SECTORS_PER_TRACK || side >= SIDES {
            return None;
        }

        // TRD layout: track 0 side 0, track 0 side 1, track 1 side 0, ...
        let linear_track = track * SIDES + side;
        Some(linear_track * TRACK_SIZE + sector * SECTOR_SIZE)
    }

    /// Read from a Beta disk I/O port.
    fn read_port(&mut self, port: u16) -> u8 {
        match port & 0xFF {
            0x1F => {
                // Status register — reading clears INTRQ
                self.intrq = false;
                let mut s = self.status;
                if !self.disk_ready() {
                    s |= ST_NOT_READY;
                } else if matches!(
                    self.command,
                    CmdType::None
                        | CmdType::Restore
                        | CmdType::Seek
                        | CmdType::Step
                        | CmdType::ForceInterrupt
                ) && self.rotation >= TSTATES_PER_REVOLUTION - INDEX_PULSE_TSTATES
                {
                    s |= ST_INDEX;
                }
                s
            }
            0x3F => self.track,
            0x5F => self.sector,
            0x7F => {
                // Data register — during sector read, return next byte
                if self.command == CmdType::ReadSector && self.drq {
                    let byte = if self.buf_pos < self.sector_buf.len() {
                        self.sector_buf[self.buf_pos]
                    } else {
                        0
                    };
                    self.buf_pos += 1;
                    if self.buf_pos >= SECTOR_SIZE {
                        // Sector complete
                        self.drq = false;
                        self.status &= !ST_BUSY;
                        self.status &= !ST_DRQ;
                        self.intrq = true;
                    }
                    byte
                } else {
                    self.data
                }
            }
            0xFF => {
                // System register: bit 7 = INTRQ, bit 6 = DRQ
                let mut val = 0x3F; // bits 0-5 = active drives etc.
                if self.intrq {
                    val |= 0x80;
                }
                if self.drq {
                    val |= 0x40;
                }
                val
            }
            _ => 0xFF,
        }
    }

    /// Write to a Beta disk I/O port.
    fn write_port(&mut self, port: u16, val: u8) {
        match port & 0xFF {
            0x1F => self.execute_command(val),
            0x3F => self.track = val,
            0x5F => self.sector = val,
            0x7F => {
                self.data = val;
                if self.writing.sector.is_some() {
                    self.drq = false;
                    self.status &= !ST_DRQ;
                }
            }
            0xFF => {
                self.system = val;
                self.drive = val & 0x03;
                self.side = u8::from(val & 0x10 == 0);
            }
            _ => {}
        }
    }

    /// Execute a WD1793 command.
    fn execute_command(&mut self, cmd: u8) {
        self.intrq = false;
        // Any other command replaces a write under way.
        if self.writing.sector.take().is_some() {
            self.drq = false;
        }

        match cmd & 0xF0 {
            // Type I: Restore
            0x00 => {
                self.command = CmdType::Restore;
                self.track = 0;
                self.status = if self.disk_ready() {
                    ST_TRACK_0
                } else {
                    ST_NOT_READY
                };
                self.intrq = true;
            }
            // Type I: Seek
            0x10 => {
                self.command = CmdType::Seek;
                self.track = self.data;
                self.status = if self.track == 0 { ST_TRACK_0 } else { 0 };
                if !self.disk_ready() {
                    self.status |= ST_NOT_READY;
                }
                self.intrq = true;
            }
            // Type I: Step
            0x20 | 0x30 => {
                self.command = CmdType::Step;
                self.status = if self.track == 0 { ST_TRACK_0 } else { 0 };
                self.intrq = true;
            }
            // Type I: Step-In
            0x40 | 0x50 => {
                self.command = CmdType::Step;
                if self.track < 79 {
                    self.track += 1;
                }
                self.status = 0;
                self.intrq = true;
            }
            // Type I: Step-Out
            0x60 | 0x70 => {
                self.command = CmdType::Step;
                if self.track > 0 {
                    self.track -= 1;
                }
                self.status = if self.track == 0 { ST_TRACK_0 } else { 0 };
                self.intrq = true;
            }
            // Type II: Read Sector
            0x80 | 0x90 => {
                self.command = CmdType::ReadSector;
                if let Some(data) = self.read_sector_data() {
                    self.sector_buf[..SECTOR_SIZE].copy_from_slice(&data);
                    self.buf_pos = 0;
                    self.drq = true;
                    self.status = ST_BUSY | ST_DRQ;
                } else {
                    self.status = ST_RECORD_NOT_FOUND;
                    self.intrq = true;
                }
            }
            // Type II: Write Sector
            0xA0 | 0xB0 => {
                self.command = CmdType::WriteSector;
                if !self.disk_ready() {
                    self.status = 0; // Reading it adds Not Ready.
                    self.intrq = true;
                } else if !self.is_disk_writable(usize::from(self.drive)) {
                    self.status = ST_WRITE_PROTECT;
                    self.intrq = true;
                } else {
                    self.status = ST_BUSY;
                    self.writing.sector = Some(self.search_for_sector(cmd & 0x10 != 0));
                }
            }
            // Type III: Read Address
            0xC0 => {
                self.command = CmdType::ReadAddress;
                self.status = 0;
                self.data = self.track;
                self.intrq = true;
            }
            // Type III: Read Track (not implemented)
            0xE0 => {
                self.command = CmdType::ReadAddress;
                self.status = 0;
                self.intrq = true;
            }
            // Type III: Write Track (not implemented, so no disk can be formatted)
            0xF0 => {
                self.command = CmdType::WriteSector;
                self.status = ST_WRITE_PROTECT;
                self.intrq = true;
            }
            // Type IV: Force Interrupt
            0xD0 => {
                if self.status & ST_BUSY == 0 {
                    self.command = CmdType::ForceInterrupt;
                }
                self.status &= !(ST_BUSY | ST_DRQ);
                self.drq = false;
                if cmd & 0x0F != 0 {
                    self.intrq = true;
                }
            }
            _ => {}
        }
    }
}

impl Default for BetaDisk {
    fn default() -> Self {
        Self::new()
    }
}

impl Peripheral for BetaDisk {
    /// Claims I/O ports `$1F`, `$3F`, `$5F`, `$7F`, and `$FF` — but
    /// only while TR-DOS ROM is paged in. When paged out, the Beta
    /// disk is electrically detached from the bus and these ports
    /// revert to whatever else the machine decodes for them
    /// (typically the Kempston joystick at `$1F` or the floating bus).
    fn claims_port(&self, port: u16) -> bool {
        if !self.trdos_paged {
            return false;
        }
        matches!(port & 0xFF, 0x1F | 0x3F | 0x5F | 0x7F | 0xFF)
    }

    fn read(&mut self, port: u16) -> u8 {
        self.read_port(port)
    }

    fn write(&mut self, port: u16, val: u8) {
        self.write_port(port, val)
    }

    /// Magic TR-DOS paging on M1 fetch.
    ///
    /// M1 fetch in `$3D00-$3DFF` while TR-DOS is paged out transitions
    /// to paged-in. M1 fetch at `$4000` or above while paged in
    /// transitions back to paged out. The `$3Dxx` trigger is always
    /// inside ROM space (all Spectrum variants map ROM to the first
    /// 16 KB), so no external "am I in ROM?" context is needed — the
    /// trigger address implies it.
    fn on_m1(&mut self, addr: u16) {
        if !self.trdos_paged {
            if (0x3D00..=0x3DFF).contains(&addr) {
                self.trdos_paged = true;
            }
        } else if addr >= 0x4000 {
            self.trdos_paged = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magic_paging() {
        let mut beta = BetaDisk::new();
        assert!(!beta.trdos_paged);

        beta.on_m1(0x3D00);
        assert!(beta.trdos_paged);

        beta.on_m1(0x0000);
        assert!(beta.trdos_paged); // Stays paged in ROM space

        beta.on_m1(0x4000);
        assert!(!beta.trdos_paged);
    }

    #[test]
    fn ports_only_active_when_paged() {
        let mut beta = BetaDisk::new();
        assert!(!beta.claims_port(0x1F));

        beta.trdos_paged = true;
        assert!(beta.claims_port(0x1F));
        assert!(beta.claims_port(0xFF));
        assert!(!beta.claims_port(0xFE));
    }

    #[test]
    fn restore_command() {
        let mut beta = BetaDisk::new();
        beta.track = 10;
        beta.execute_command(0x00); // Restore
        assert_eq!(beta.track, 0);
        assert!(beta.intrq);
    }

    #[test]
    fn seek_command() {
        let mut beta = BetaDisk::new();
        beta.data = 20;
        beta.execute_command(0x10); // Seek
        assert_eq!(beta.track, 20);
        assert!(beta.intrq);
    }

    #[test]
    fn type_i_index_reports_a_pulse_each_revolution_for_inserted_media() {
        let mut beta = BetaDisk::new();
        beta.insert_disk(0, vec![0; DISK_SIZE]);
        beta.write(0x1f, 0x00);
        for phase in 0..TSTATES_PER_REVOLUTION {
            if matches!(phase, 0 | 692_999 | 693_000 | 699_999) {
                let expected = if phase >= 693_000 { ST_INDEX } else { 0 };
                assert_eq!(beta.read(0x1f) & ST_INDEX, expected, "phase {phase}");
            }
            beta.tick_tstate();
        }
        assert_eq!(beta.index_phase(), 0);
        assert_eq!(beta.read(0x1f) & ST_INDEX, 0);

        assert!(beta.restore_index_phase(699_999));
        assert!(!beta.restore_index_phase(700_000));
        assert_eq!(beta.read(0x1f) & ST_INDEX, ST_INDEX);
        beta.eject_disk(0);
        assert_eq!(beta.read(0x1f) & (ST_INDEX | ST_NOT_READY), ST_NOT_READY);
    }

    #[test]
    fn port_ff_selects_both_heads_and_sector_drq_is_independent_of_index() {
        let mut beta = BetaDisk::new();
        let mut disk = vec![0; DISK_SIZE];
        disk[0] = 0x81;
        disk[TRACK_SIZE] = 0x82;
        beta.insert_disk(0, disk);
        assert!(beta.restore_index_phase(699_999));

        for (system, expected) in [(0x1c, 0x81), (0x0c, 0x82)] {
            beta.write(0xff, system);
            beta.write(0x1f, 0x80);
            assert_eq!(beta.read(0x1f) & ST_DRQ, ST_DRQ);
            assert_eq!(beta.read(0x7f), expected);
            for _ in 1..SECTOR_SIZE {
                beta.read(0x7f);
            }
            assert_eq!(beta.read(0x1f) & ST_DRQ, 0);
        }

        beta.write(0x1f, 0xa0);
        assert_eq!(beta.read(0x1f), ST_WRITE_PROTECT);
        beta.reset();
        assert!(beta.has_disk(0));
        assert!(!beta.trdos_paged);
        assert_eq!(beta.index_phase(), 0);
    }

    #[test]
    fn read_sector() {
        let mut beta = BetaDisk::new();
        // Create a minimal TRD image
        let mut disk = vec![0u8; DISK_SIZE];
        // Put some data in track 0, side 0, sector 1 (offset 0)
        disk[0] = 0xAB;
        disk[255] = 0xCD;
        beta.insert_disk(0, disk);

        beta.track = 0;
        beta.sector = 1;
        beta.side = 0;
        beta.drive = 0;
        beta.execute_command(0x80); // Read Sector

        assert!(beta.drq);
        assert_eq!(beta.status & ST_BUSY, ST_BUSY);

        // Read first byte
        let b = beta.read(0x7F);
        assert_eq!(b, 0xAB);

        // Read remaining bytes
        for _ in 1..255 {
            beta.read(0x7F);
        }
        let last = beta.read(0x7F);
        assert_eq!(last, 0xCD);

        // Sector complete
        assert!(!beta.drq);
        assert!(beta.intrq);
    }
}
