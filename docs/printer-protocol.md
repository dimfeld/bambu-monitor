# Bambu Lab A1 local protocol

These are implementation notes from public sources. Tests use synthetic reports.
No physical A1 has been tested.

## Connection modes

Start with the normal cloud connection. Keep Bambu Studio and Handy in use.
The [OpenBambu mode table](https://wiki.openbambu.org/guides/connection-modes)
and the [Home Assistant integration](https://github.com/greghesp/ha-bambulab/blob/main/docs/index.mdx)
report that third-party status reads continue to work on restricted firmware.
LAN Only mode disconnects the printer from Bambu Cloud. Developer Mode enables
additional operations. Neither is expected to be necessary for status reads.
See [Bambu Lab's description of Developer Mode](https://blog.bambulab.com/updates-and-third-party-integration-with-bambu-connect/).
Local camera access and full status requests can vary with firmware.
Check the IP address, serial number and LAN access code on the printer.

## Status

Use MQTT 3.1.1 over TLS on TCP port 8883. The user name is `bblp`.
Use the LAN access code as the password. Subscribe to
`device/{serial}/report`. After a successful subscription, request a full
report on `device/{serial}/request` with
`{"pushing":{"sequence_id":"0","command":"pushall"}}`.
This is the only publication. Do not poll for full reports. If the printer
ignores the request, use the fields that arrive in subsequent reports.

The [OpenBambuAPI field guide](https://github.com/Doridian/OpenBambuAPI/blob/main/mqtt.md)
describes both full and partial reports. Treat `print` status objects as
patches. If a command is present, only `push_status` refreshes status.
Some A1 reports have strings in numeric fields. An absent field keeps
its value. A JSON null clears a value. `mc_remaining_time` uses minutes.
`subtask_id` can be empty or zero for local jobs. A file name alone cannot
identify an instance of a print.

The [Home Assistant states](https://github.com/greghesp/ha-bambulab/blob/main/custom_components/bambu_lab/pybambu/const.py)
include stage 6 for a filament runout and stages 5, 16 and 30 for planned
or user pauses. Codes `07FF8007` and `07FE8007` indicate that the printer
needs confirmation after a filament load. A resume ends the old pause stage.
The [job handler](https://github.com/greghesp/ha-bambulab/blob/main/custom_components/bambu_lab/pybambu/models.py)
reports the transient code 50348044 for user cancellation.
Do not infer failure from silence, a restart or an idle report.
A sleeping or idle printer can stop sending useful reports while the socket
stays open. The monitor marks old data stale and tries to subscribe again.
The actual idle interval and the behavior after sleep need a hardware check.

## Camera

The [OpenBambu camera guide](https://wiki.openbambu.org/guides/camera-access)
identifies a JPEG stream on port 6000 for the A1.
The [Home Assistant client](https://github.com/greghesp/ha-bambulab/blob/main/custom_components/bambu_lab/pybambu/bambu_client.py)
shows the following TLS application data.

- Send four little-endian 32-bit words (64, 12288, 0, 0).
- Append the user name and the access code. Each field is 32 ASCII bytes,
  with zero bytes after the text.
- Read a 16-byte header. The first little-endian 32-bit word gives the JPEG
  length without the header. Read that many bytes. TLS record boundaries
  do not specify image boundaries.

[Other clients report contention](https://github.com/Ajimaru/OctoPrint-BambuCam)
when Studio or Handy also displays video. The device limit is unknown.
Use one upstream stream for all viewers and close it after the idle time.
The monitor does not change printer settings. All protocol code is original.

## Hardware test procedure

1. Record the A1 firmware version and connection mode. Verify the two TLS
   certificate fingerprints on a trusted network. See [deployment](deployment.md).
2. Check that status loads while the printer is idle, then during a print.
   Compare the file, layer, progress, time, temperatures and errors with the
   printer display. Check which fields arrive after the full report request.
3. Observe pause, resume and a terminal state. Run the same file twice.
   Verify that history shows separate jobs. Check a filament change when possible.
4. Interrupt the monitor's network connection and restart the server during
   a print. Check for a stale indication, recovery and one history entry.
   Check sleep and a printer power cycle while the printer is idle.
5. Open two monitor viewers. Check Studio and Handy with the viewers open and
   after the idle timeout. Record any connection limit. Test with the camera off.
