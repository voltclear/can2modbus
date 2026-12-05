# TODO

## CAN

- [ ] **CAN FD.** Only classic CAN (up to 8 data bytes) is supported.
  - `CanFrame` holds at most 8 bytes. FD needs up to 64 bytes plus the FD and
    bit-rate-switch (BRS) flags.
  - SLCAN: the CANable 2.0 firmware (canable2-fw) sends and receives FD frames
    with its own non-standard commands. `d`/`D` are FD frames without BRS and
    `b`/`B` with BRS. The length digit goes up to `F` (9=12, A=16, B=20, C=24,
    D=32, E=48, F=64 bytes), and `Y2`/`Y5` set the data bitrate to 2 or 5 Mbit/s.
    These lines are currently skipped (logged at debug level). FD support in
    that firmware is marked beta.
  - SocketCAN: use `CanFdSocket` and `CanFdFrame` from the `socketcan` crate.
  - On CANable 2.0, the candleLight (gs_usb) firmware has no FD support.
  - Check whether dbc-codegen generates usable code for FD messages in the DBC
    files.
- [ ] **SLCAN speed limit.** SLCAN sends each frame as text, about 2.5 times
  its size: a standard 8-byte frame is 22 bytes (`t1238` + 16 hex digits +
  `\r`), an extended one 27. The adapter's USB link is full speed (12 Mbit/s),
  which in practice carries about 0.5–1 MB/s.
  - Classic CAN at 1 Mbit/s with the bus 100% busy is about 7,000–8,500
    frames/s, or about 200 KB/s of text. That fits.
  - CAN FD with 64-byte frames at 5 Mbit/s data and the bus 100% busy is about
    5,000 frames/s × 134 bytes ≈ 700 KB/s. That is close to the USB limit, so
    frames may be dropped.
  - Before relying on SLCAN at high bus load, measure it on real hardware: send
    a burst with `cangen` or another adapter and compare the counts. If it
    can't keep up, use SocketCAN (native controller, or candleLight/gs_usb) or
    add a gs_usb backend (binary protocol).
- [ ] Test with a real MKS CANable 2.0 on Windows, macOS and Linux:
  - USB VID:PID `16d0:117e` (used by `slcan` auto-detection; Makerbase may use
    other IDs). Find it with `can2modbus --list-can-ports`.
  - Whether Windows 10/11 needs a driver (the inbox USB serial driver is expected
    to work).
  - Unplugging and replugging while running (the bridge reopens every second).
- [ ] Test SocketCAN on real Linux (`vcan0` or the embedded target); WSL2's
  kernel has no `vcan`. Only the "No such device" error path has been tested.
- [ ] Transmit path: the bridge only receives so far. `CanBus::send` exists
  for both backends; Modbus writes should become CAN frames built with the
  generated DBC code.
- [ ] SLCAN gives no transmit confirmation, no error frames and no hardware
  timestamps. Consider polling the status flags (`F`/`E` command) to report bus
  errors and bus-off.
- [ ] dbc-codegen truncates instead of rounding when encoding (3.25 V becomes
  raw 3249). The test `cell_voltages_encode_group_1` is ignored until that's
  fixed.

## Modbus

- [x] Modbus TCP server on `--modbus-bind` (default `0.0.0.0:502`): all four
  tables, any address readable (unused ones read 0). Input registers 0–1 hold
  the heartbeat sequence number (u32, high word first).
- [x] Map DBC signals to Modbus (`database/<name>.csv`, checked by build.rs).
- [x] Writes (functions 05/06/15/16 to coils and holding registers) sent as
  CAN frames at the message's cycle time.
- [ ] Writable multiplexed signals, float (`SIG_VALTYPE_`) signals, extended
  multiplexing.
- [ ] Transmitted messages: signals no client has written are sent as 0. Consider
  initial values from the DBC (`GenSigStartValue`), and a way to stop sending.
- [ ] Our own transmitted frames aren't received back on SocketCAN, so input
  statuses/registers mapped from a message the bridge sends only change if
  another node sends it.
- [ ] Show the computer's IP addresses in the app. `0.0.0.0` isn't an address
  a client can connect to.
