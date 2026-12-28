# Install Bambu Monitor on iPhone

Use a Mac with Xcode, Swift 6 and an iOS 18 or later SDK. The app targets
iPhone. You can test with the [demo server](../README.md#try-the-demo)
before you sign the app. For the physical phone, first set up a
[private HTTPS route](deployment.md#give-the-phone-private-https-access).

## Configure Xcode and sign the app

1. Sign in to your Apple Developer account in Xcode. Select the team that
   owns your app identifiers and APNs key.
2. Create `ios/Config/Local.xcconfig`. Replace both example values below.
   Use your own explicit bundle identifier and 10-character team ID.
   This file is ignored by source control.

   ```xcconfig
   MONITOR_BUNDLE_ID = com.example.BambuMonitor
   DEVELOPMENT_TEAM = ABCDE12345
   ```

3. Open `ios/BambuMonitor.xcodeproj`. Select the **BambuMonitor** scheme.
   Check **Signing & Capabilities** for the app and widget extension.
   Use automatic signing with the same team on both targets. The extension
   adds `.widgets` to the app identifier. Resolve any registration or
   provisioning errors before you continue.
4. Enable **Push Notifications** on the main app ID. Check that its profile
   includes the [APNs entitlement](https://developer.apple.com/documentation/usernotifications/registering-your-app-with-apns).
   The project supplies `aps-environment` in the app entitlements and
   `NSSupportsLiveActivities` in the app Info.plist. The embedded WidgetKit
   extension contains the Live Activity views. The app and extension compile
   the same `PrintAttributes` type. No App Group is required.
5. Pair the iPhone with the Mac and trust it. Follow Apple's instructions
   to [enable Developer Mode](https://developer.apple.com/documentation/xcode/enabling-developer-mode-on-a-device/)
   for a development install. Select the phone as the run destination.
   Choose **Product → Run**. Use Debug for a development provisioning profile.

## Connect the app

Open **Settings** in Bambu Monitor. Enter the server's HTTPS base URL without
`/api/v1`. Enter the API token from `/etc/bambu-monitor/api-token`. Keep the
A1 access code on the server. Tap **Save**. Allow local network access if
iOS asks. Use HTTP only for a simulator on loopback. On a physical phone,
`127.0.0.1` refers to the phone itself.

The app stores the bearer token in the device Keychain. The server address,
preferences and last status are in the app's local settings. Changing the
address requires a new token. If you turn off both alerts and Live Activities
while offline, the app saves the removal request. It tries again when the
connection returns or the app reopens. Check for a warning in **Settings**.
After removal succeeds, use **Forget server** to remove the local settings
and token. Once the token is gone the app cannot retry the removal.

Check the connection state, revision and time of the last report in
**Settings**. If the app shows cached data, check the private network,
certificate and URL. If the server rejects the token, enter it again and
save. A printer authentication failure refers to the LAN access code.

## Enable APNs on the server

This step is optional. Dashboard, camera and history work without APNs.
Notifications can display file names on the Lock Screen. Use the iPhone
preview settings to control their visibility.

1. In the Apple Developer account, create or select a key for Apple Push
   Notifications. Use a key authorized for your app and APNs environment.
   Record the team ID and key ID. Keep the Apple-issued signing key private.
   See [token-based APNs authentication](https://developer.apple.com/documentation/usernotifications/establishing-a-token-based-connection-to-apns).
2. Transfer the `.p8` file to the server through a private channel. From
   its protected directory, install it with the following command.

   ```sh
   sudo install -o bambu-monitor -g bambu-monitor -m 0600 AuthKey.p8 /etc/bambu-monitor/AuthKey.p8
   ```

3. Edit the existing notifications section in `/etc/bambu-monitor/config.toml`.
   Replace the example values. Use the main app's bundle identifier.

   ```toml
   [notifications]
   enabled = true
   environment = "sandbox"
   team_id = "ABCDE12345"
   key_id = "F123456789"
   bundle_id = "com.example.BambuMonitor"
   signing_key = "/etc/bambu-monitor/AuthKey.p8"
   ```

4. Run `sudo systemctl restart bambu-monitor`. Check
   `sudo journalctl -u bambu-monitor -n 30 --no-pager`. If the key or
   configuration is invalid, the server can continue monitoring with APNs off.
5. Turn on **Print alerts** in the app, choose the events, tap **Save**
   and allow notifications. Return to **Settings**. Check the registration
   message and tap **Send test notification**. The server accepts one test
   per device per UTC minute. Check the phone for actual receipt.

| Xcode configuration | Signed APNs entitlement | Server environment |
| --- | --- | --- |
| Debug for development | `development` | `sandbox` |
| Release for distribution, including TestFlight | `production` | `production` |

Use a matching profile, build and server environment. If you customize
signing, check both `APS_ENVIRONMENT` and `PUSH_ENVIRONMENT` in Xcode.
The server dispatches to one environment at a time. Reopen the app after
a build or device change to refresh the registration.

## Live Activities

Enable **Live Activities** in the app and tap **Save**. Allow Live Activities
for the app in iPhone Settings. The foreground app can start an activity when
it detects an active job. For a remote start, the app must first register a
push-to-start token. iOS must then provide the per-activity token and the app
must be able to send it to the server. Keep the private network available
while the phone is locked. See [Apple's remote start and update procedure](https://developer.apple.com/documentation/activitykit/starting-and-updating-live-activities-with-activitykit-push-notifications).

iOS controls delivery and update frequency. A Live Activity can go stale
after 15 minutes without an update. Apple limits an active presentation to
[eight hours](https://developer.apple.com/documentation/activitykit/displaying-live-data-with-live-activities).
Open the app to check a long print after expiry. The app tracks observed
dismissals to avoid starting the same activity again. Print monitoring and
completion alerts continue independently of the activity.

## Physical phone checks

- Open a print on the dashboard. Compare status and history with the A1.
  Rotate the camera view and zoom. Leave the camera, lock the phone and
  reopen it. Check that the connection and image recover.
- Change between Wi-Fi and the private remote route. Check the stale label,
  reconnect and return to current progress. Verify that a bad API token
  gives a separate authentication error.
- Test alert delivery with the app in the background. Check completion,
  failure, filament and unexpected pause separately. Tap an alert and verify
  the print details. Check the optional start alert and disabled preferences.
- Start a job with the app closed after registration. Check remote start,
  the countdown, changed progress, pause, resume and the terminal state on
  the Lock Screen and, if available, Dynamic Island. Test a manual dismissal.
- Repeat a reconnect and server restart during a print. Verify one history
  record and one terminal alert. Test a print longer than eight hours when
  possible. Use a dedicated test database and matching APNs environment
  if you use mock scenarios.
