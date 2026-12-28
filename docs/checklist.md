# Implementation checklist

- [x] Check the A1 protocol and document the hardware assumptions.
- [x] Build the read-only MQTT monitor, mock printer, status API and event stream.
- [x] Share the on-demand camera and test frame handling.
- [x] Store print history and recover print identity after a restart.
- [x] Register devices and send notifications with a durable delivery queue.
- [x] Support ActivityKit push-to-start, updates and end events.
- [ ] Build the iPhone dashboard, camera, history, settings and Live Activity.
- [ ] Test the app and the server together with the mock printer.
- [ ] Document the API, systemd service, private network and iPhone setup.

## Checks that need equipment

- [ ] Test the owner's A1 with its installed firmware. See [the test procedure](printer-protocol.md).
- [ ] Sign and install the app on an iPhone. Test APNs and the Live Activity on that phone.
- [ ] Check the systemd service and HTTPS route on the target Linux host.
