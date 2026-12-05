# DBC files and Modbus maps

Each `<name>.dbc` here is compiled into the program, and `<name>.csv` is its
Modbus map. One map is chosen at build time; the default is `SimpBMS.csv`.
See [BUILD.md](../BUILD.md#build-options-can-interface-and-modbus-map) for how
to choose, and the [README](../README.md#modbus-map) for the map file format.

| Device | DBC file | Map file | Source of the DBC file |
|---|---|---|---|
| SimpBMS | `SimpBMS.dbc` | `SimpBMS.csv` (default) | <https://github.com/jamiejones85/DBC-files> |
| EMUS G1 BMS | `EMUS-G1-BMS-DBC-v1_0_2.dbc` | `EMUS-G1-BMS-DBC-v1_0_2.csv` | <https://emusbms.com/manuals-downloads> |
| EMUS Mini3 BMS | `EMUS-MINI3-BMS-DBC-v1_0_0.dbc` | `EMUS-MINI3-BMS-DBC-v1_0_0.csv` | <https://emusbms.com/manuals-downloads> |
| DTI HV500 motor inverter | `inverter.dbc` | `inverter.csv` | <https://github.com/uofmelectricboat/tide-dbc> |
| OpenInverter (CAN_IO control message) | `BugPlug-OpenInverter.dbc` | `BugPlug-OpenInverter.csv` | <https://github.com/jamiejones85/DBC-files> |

The DBC files are used as published, except that `build.rs` works around
contents dbc-codegen can't compile: unset (`[0|0]`) or impossible ranges, and
value names on 1-bit signals. The build prints a warning for each change
([BUILD.md](../BUILD.md#can-messages-from-dbc-files)).

Every map has a `sim` column with realistic values for `--can-interface sim`.
Two devices also have a simulator that models them (`--can-interface bms-sim`
for SimpBMS, `inv-sim` for the HV500; see the
[README](../README.md#simulators)).
Input registers 0-1 are always the heartbeat sequence number. 32-bit values
are high word first.

## BMS: SimpBMS, EMUS G1, EMUS Mini3

The three BMS maps share one input register layout, so a Modbus client works
with any of them:

| Input register | Value | Unit |
|---|---|---|
| 2 | State of charge | % |
| 3 | State of health | % |
| 4-5 | Pack voltage (u32; not sent by the EMUS Mini3) | 0.01 V |
| 6-7 | Pack current (i32) | 0.1 A |
| 8, 9 | Lowest, highest cell voltage | mV |
| 10, 11 | Lowest, highest temperature | °C (EMUS), K (SimpBMS) |
| 12 | Average (EMUS) or battery (SimpBMS) temperature | 0.1 °C |
| 13-14, 15-16 | Charge voltage limit, charge current limit (u32) | 0.1 V, 0.1 A |
| 17, 18 | Minimum discharge voltage, discharge current limit | 0.1 V, 0.1 A |

Specific to each BMS:

| Map | Registers | Value |
|---|---|---|
| EMUS | Input registers 19-22 | Average cell voltage (mV), remaining charge (0.1 Ah), remaining energy (0.01 kWh), number of cells |
| EMUS | Input status 0-4 | Battery contactor, pre-charge contactor, charger enabled, charging interlock, fast charge |
| SimpBMS | Input register 30 | State: 1 Ready, 2 Drive, 3 Charge, 4 Precharge, 5 Error |
| SimpBMS | Input registers 31-38 | Alarm flag bytes 0-3, warning flag bytes 0-3 |

## DTI HV500 motor inverter (`inverter.csv`)

The inverter sends its status every 100 ms; the bridge sends a command
message right away when a client writes it, then every 100 ms.

| Table | Addresses | Value | Unit |
|---|---|---|---|
| Input register | 2-3 | Electrical RPM (i32) | ERPM |
| Input register | 4 | Duty cycle (negative = regenerating) | 0.1 % |
| Input register | 5 | DC input voltage | V |
| Input register | 6, 7 | AC (motor) current, DC current | 0.1 A |
| Input register | 8, 9 | Inverter, motor temperature | 0.1 °C |
| Input register | 10 | Fault code (0 = no fault) | |
| Input register | 11-12, 13-14 | FOC currents Id, Iq (i32) | 0.01 A |
| Input register | 15, 16 | Throttle, brake | % |
| Input register | 17, 18 | Drive enabled (0/1), CAN map version (23 = V2.3) | |
| Input status | 0-3, 4-7 | Digital inputs 1-4, digital outputs 1-4 | |
| Input status | 8-18 | Active limits: capacitor temperature, DC current, drive enable, IGBT temperature rise, IGBT temperature, input voltage, motor temperature rise, motor temperature, minimum RPM, maximum RPM, power | |
| Holding register | 0 | Drive enable command (1 = allow) | |
| Holding register | 1, 2 | Target AC current, target brake current | 0.1 A |
| Holding register | 3-4 | Target speed (i32) | ERPM |
| Holding register | 5 | Target position | 0.1° |
| Holding register | 6, 7 | Target current, target brake current, relative | 0.1 % |
| Holding register | 8, 9 | Maximum AC current, maximum AC brake current (negative) | 0.1 A |
| Holding register | 10, 11 | Maximum DC current, maximum DC brake current (negative) | 0.1 A |
| Coil | 0-3 | Digital outputs 1-4 | |

The HV500 follows the last control command it received (AC current, brake
current, speed, position or relative current), so write only one of holding
registers 1-7.

## OpenInverter CAN_IO (`BugPlug-OpenInverter.csv`)

`CAN_IO` (ID 0x001) is a control message the bridge sends to the inverter. Its
DBC file sets no cycle time, so it is sent only when a client writes a coil.

| Coil / input status | Value |
|---|---|
| 0 | Cruise |
| 1 | Start |
| 2 | Brake |
| 3 | Forward |
| 4 | Reverse |
| 5 | BMS allows driving |

The input statuses show the same bits as last seen on the bus, including the
bridge's own frames.
