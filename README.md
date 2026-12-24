# peripheral-sinclair-zx-spectrum-beta-disk

Technology Research's Beta 128 disk interface and TR-DOS paging for the ZX
Spectrum, as a Rust crate you can use on its own.

| Crate | Registry |
|---|---|
| [`emu198x-peripheral-sinclair-zx-spectrum-beta-disk`](https://github.com/emu198x/peripheral-sinclair-zx-spectrum-beta-disk/tree/main/crates/emu198x-peripheral-sinclair-zx-spectrum-beta-disk) | [crates.io](https://crates.io/crates/emu198x-peripheral-sinclair-zx-spectrum-beta-disk) |

Part of [Emu198x](https://emu198x.github.io/), a family of cycle-accurate
retro-computing emulators. The Pentagon 128 and the Scorpion ZS-256 use it.

## What it models

The Beta 128 is the standard floppy system of the Pentagon, Scorpion and other
Eastern European Spectrum clones. The crate models:

- **TR-DOS ROM paging:** an M1 fetch in `$3D00-$3DFF` pages the TR-DOS ROM
  in, and an M1 fetch at `$4000` or above pages it out. The ports answer only
  while it is paged in.
- **A WD1793 controller:** the status, track, sector and data registers at
  ports `$1F`, `$3F`, `$5F` and `$7F`. It runs the Type I seek commands,
  Read Sector, Read Address and Force Interrupt.
- **The system register at port `$FF`:** drive and side select, with INTRQ and
  DRQ read back.
- **Disks:** up to four drives holding `.trd` images of 655,360 bytes.
- **The index hole:** a pulse once per revolution, at 300 RPM, driven by the
  host's T-state clock.

The crate implements the `Peripheral` trait from
[`emu198x-bus-sinclair-zx-spectrum`](https://crates.io/crates/emu198x-bus-sinclair-zx-spectrum).
A machine that owns one calls its hooks from its own bus handler. The crate
depends on no machine, and it does not hold the TR-DOS ROM.

It models a single Beta 128. The source does not distinguish hardware
revisions or clone variants, and I have not checked whether any behaves
differently.

## Using it

```rust
use emu198x_bus_sinclair_zx_spectrum::Peripheral;
use emu198x_peripheral_sinclair_zx_spectrum_beta_disk::BetaDisk;

let mut beta = BetaDisk::new();
beta.insert_disk(0, vec![0; 655_360]); // a blank 80-track, double-sided TRD
beta.on_m1(0x3D00); // the CPU fetches in the TR-DOS trap range
assert!(beta.trdos_paged);
beta.write(0x1F, 0x80); // WD1793: Read Sector
assert_eq!(beta.read(0x7F), 0);
```

The [API documentation](https://docs.rs/emu198x-peripheral-sinclair-zx-spectrum-beta-disk)
is on docs.rs.

## How it is checked

The tests are unit tests in
[`src/lib.rs`](https://github.com/emu198x/peripheral-sinclair-zx-spectrum-beta-disk/blob/main/crates/emu198x-peripheral-sinclair-zx-spectrum-beta-disk/src/lib.rs).
They name no outside source. The only citation in the source is for the
rotation speed: the Technology Research *Beta 128* manual, section 1.1, says
the disk turns at 300 RPM.

| Area | Checked against |
|---|---|
| TR-DOS paging and port claiming | The crate's own behaviour; no outside source named |
| Restore, Seek and Read Sector | The crate's own behaviour; no outside source named |
| Index pulse and side select | The crate's own behaviour; the 300 RPM figure comes from the *Beta 128* manual, section 1.1 |

No test here compares the crate with a real Beta 128 or with another emulator.

## Known accuracy bugs

Every Emu198x chip shares one issue tracker, in the
[emulator's repository](https://github.com/emu198x/emu198x/issues?q=is%3Aissue%20is%3Aopen%20label%3Achip%3Asinclair-zx-spectrum-beta-disk),
where this crate's issues carry the
`chip:sinclair-zx-spectrum-beta-disk` label. This list was last
checked against it on 10 December 2026.

- **Writes do not work.** Write Sector reports write protect and changes
  nothing. A write to the data register only updates the register, and no
  byte reaches a sector. Guest TR-DOS SAVE cannot succeed.
  ([emu198x#46](https://github.com/emu198x/emu198x/issues/46))

## Uncertainties

These are places where I don't know that the crate is right.

- **The index pulse width.** The source approximates the index hole with a
  2 ms active interval. I have no measurement of the real width.

## Not modelled

- **Write Sector** (see the bug above) and **Write Track.** Both report write
  protect.
- **Read Track.** The command is accepted and behaves as Read Address.

## Reporting a difference from real hardware

Open an issue on
[emu198x/emu198x](https://github.com/emu198x/emu198x/issues/new/choose),
whether you use this crate on its own or inside the emulator. This
repository takes pull requests but not issues, so that every report is in
one place and nobody has to know which chip is at fault before filing.

The most useful reports name the clone and the TR-DOS version, include the
program or command sequence, and say what real hardware does and how you
know: a manual page, a recording, or a test from a suite.

## Contributing

See the [contributing guide](https://github.com/emu198x/.github/blob/main/CONTRIBUTING.md).
A fix should cite the hardware source it follows and come with a test that
fails without it.

## Releases and licence

The crate is versioned on its own and bumps only when it changes; see the
[changelog](https://github.com/emu198x/peripheral-sinclair-zx-spectrum-beta-disk/blob/main/crates/emu198x-peripheral-sinclair-zx-spectrum-beta-disk/CHANGELOG.md).
Releases go through release-plz: merging its release pull request tags the
crate and publishes it.

Licensed under MIT or Apache-2.0, whichever you prefer. The repository's
`docs/provenance.md` says how we checked the code.
