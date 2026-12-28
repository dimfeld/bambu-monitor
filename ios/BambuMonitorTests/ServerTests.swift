#if targetEnvironment(simulator)
    @preconcurrency import ActivityKit
    import SwiftUI
    import UIKit
    import XCTest
    @testable import BambuMonitor

    private final class RotatingHost<Content: View>: UIHostingController<Content> {
        var orientations: UIInterfaceOrientationMask = .allButUpsideDown
        override var supportedInterfaceOrientations: UIInterfaceOrientationMask { orientations }
    }

    /// Run with scripts/test-ios.py. Use a separate bundle and Keychain service.
    final class ServerTests: XCTestCase {
        @MainActor
        func testLocalActivityLifecycle() async throws {
            guard Bundle.main.bundleIdentifier == "org.example.BambuMonitor.Smoke" else {
                throw XCTSkip("Use the simulator test script for an isolated ActivityKit test.")
            }
            guard ActivityAuthorizationInfo().areActivitiesEnabled else {
                throw XCTSkip("Live Activities are disabled on this simulator.")
            }
            let attributes = PrintAttributes(printerName: "Demo A1", jobID: 42, filename: "Planter")
            let suite = UUID().uuidString
            let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
            defer { defaults.removePersistentDomain(forName: suite) }
            let push = PushController(storage: LocalStorage(defaults: defaults))
            push.configure(client: nil, preferences: Preferences(liveActivities: true))
            var snapshot = PrinterState(
                printerId: "demo", printerName: attributes.printerName, connectionState: .connected,
                lastUpdateAt: .now, revision: 1,
                print: PrintInfo(
                    jobId: attributes.jobID, filename: attributes.filename, state: .printing,
                    progressPercent: 50, remainingSeconds: 1800,
                    estimatedCompletionAt: .now.addingTimeInterval(1800)),
                temperatures: Temperatures(), alerts: Alerts(),
                camera: CameraStatus(enabled: false, available: false))
            let live = try Activity<PrintAttributes>.request(
                attributes: attributes,
                content: ActivityContent(
                    state: snapshot.activityContent, staleDate: .now.addingTimeInterval(900)), pushType: nil)
            XCTAssertEqual(live.activityState, .active)
            XCTAssertEqual(live.content.state.progress, 50)
            snapshot.connectionState = .disconnected
            push.update(snapshot)
            for _ in 0..<40 where live.content.state.connected {
                try? await Task.sleep(for: .milliseconds(50))
            }
            XCTAssertFalse(live.content.state.connected)
            XCTAssertEqual(live.activityState, .active)
            snapshot.connectionState = .connected
            snapshot.print.state = .paused
            snapshot.print.estimatedCompletionAt = nil
            snapshot.alerts.filamentRequired = true
            push.update(snapshot)
            for _ in 0..<40 where live.content.state.state != .paused {
                try? await Task.sleep(for: .milliseconds(50))
            }
            XCTAssertEqual(live.content.state, snapshot.activityContent)
            snapshot.print.state = .completed
            snapshot.print.progressPercent = 100
            snapshot.alerts.filamentRequired = false
            push.update(snapshot)
            for _ in 0..<40 where live.activityState == .active {
                try? await Task.sleep(for: .milliseconds(50))
            }
            let ended = live.activityState == .ended || live.activityState == .dismissed
            await live.end(nil, dismissalPolicy: .immediate)
            XCTAssertTrue(ended)
        }

        @MainActor
        func testMockServer() async throws {
            guard Bundle.main.bundleIdentifier == "org.example.BambuMonitor.Smoke" else {
                throw XCTSkip("Run scripts/test-ios.py to start an isolated mock server.")
            }
            let directory = try XCTUnwrap(ProcessInfo.processInfo.environment["MONITOR_TEST_DIRECTORY"])
            let base = URL(fileURLWithPath: directory)
            let address = try String(contentsOf: base.appending(path: "address"), encoding: .utf8)
            let token = try String(contentsOf: base.appending(path: "data/mock-token"), encoding: .utf8)
            let monitor = Monitor()
            try monitor.save(address: address, token: token, preferences: Preferences())
            defer { try? monitor.forget() }
            let scene = try XCTUnwrap(
                UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
            let appWindow = scene.keyWindow
            let supported = UIApplication.shared.supportedInterfaceOrientations(for: appWindow)
            XCTAssertTrue(supported.contains([.portrait, .landscapeLeft, .landscapeRight]))
            let testWindow = UIWindow(windowScene: scene)
            let client = try XCTUnwrap(monitor.client)
            let initial = try await client.status()
            XCTAssertEqual(initial.printerId, "mock-a1")
            let host = RotatingHost(
                rootView: RootView(monitor: monitor).environment(\.scenePhase, .active))
            testWindow.rootViewController = host
            testWindow.makeKeyAndVisible()
            defer {
                testWindow.isHidden = true
                testWindow.rootViewController = nil
                appWindow?.makeKey()
            }

            func waitFor(line: UInt = #line, _ predicate: () -> Bool) async throws {
                for _ in 0..<100 {
                    if predicate() { return }
                    try await Task.sleep(for: .milliseconds(100))
                }
                XCTFail(
                    "Timed out. Link \(monitor.link), camera \(monitor.camera.message ?? "no message").",
                    line: line)
            }
            func capture(_ name: String) async throws {
                try await Task.sleep(for: .milliseconds(500))
                let image = UIGraphicsImageRenderer(bounds: testWindow.bounds).image { _ in
                    testWindow.drawHierarchy(in: testWindow.bounds, afterScreenUpdates: true)
                }
                let attachment = XCTAttachment(image: image, quality: .medium)
                attachment.name = name
                attachment.lifetime = .keepAlways
                add(attachment)
                // Let UIKit finish the snapshot transaction before the next navigation.
                try await Task.sleep(for: .milliseconds(50))
            }
            try await waitFor { monitor.link == .online && monitor.state != nil }
            let state = try XCTUnwrap(monitor.state)
            XCTAssertEqual(state.printerId, "mock-a1")
            try await waitFor { (monitor.state?.revision ?? 0) > state.revision && monitor.camera.running }
            XCTAssertNotNil(monitor.camera.image)
            try await capture("Dashboard")
            let frame = monitor.camera.image
            try await waitFor { monitor.camera.image !== frame }
            host.rootView = RootView(monitor: monitor).environment(\.scenePhase, .background)
            try await waitFor { !monitor.camera.running && monitor.link == .connecting }
            let paused = monitor.state?.revision
            try await Task.sleep(for: .seconds(1))
            XCTAssertEqual(monitor.state?.revision, paused)
            host.rootView = RootView(monitor: monitor).environment(\.scenePhase, .active)
            try await waitFor { monitor.camera.running && monitor.state?.revision != paused }
            monitor.screen = .camera
            try await capture("Camera")
            XCTAssertTrue(monitor.camera.running)
            host.orientations = .landscapeRight
            host.setNeedsUpdateOfSupportedInterfaceOrientations()
            try await waitFor { testWindow.bounds.width > testWindow.bounds.height }
            try await capture("Landscape")
            XCTAssertTrue(monitor.camera.running)
            host.orientations = .portrait
            host.setNeedsUpdateOfSupportedInterfaceOrientations()
            try await waitFor { testWindow.bounds.width < testWindow.bounds.height }
            monitor.screen = .dashboard
            testWindow.overrideUserInterfaceStyle = .dark
            try await capture("Dark dashboard")
            testWindow.overrideUserInterfaceStyle = .light
            monitor.screen = .history
            try await waitFor { !monitor.camera.running }
            let jobs = try await client.history()
            let job = try XCTUnwrap(jobs.jobs.first)
            try await capture("History")
            let detail = try await client.job(job.id)
            XCTAssertEqual(detail.job.filename, "Helix planter.3mf")
            monitor.open(.detail(job.id))
            try await capture("Detail")
            monitor.screen = .settings
            try await capture("Settings")
            monitor.suspend()
            let restored = Monitor()
            XCTAssertEqual(restored.state?.printerId, "mock-a1")
            XCTAssertNotNil(restored.client)
            XCTAssertFalse(restored.link.display(restored.state).fresh)
            let device = UUID().uuidString
            let enabled = try await client.register(
                id: device, deviceToken: String(repeating: "a", count: 64),
                environment: "sandbox", preferences: Preferences(), startToken: nil)
            XCTAssertFalse(enabled)
            try await client.unregister(device: device)
            let wrong = try APIClient(address: address, token: UUID().uuidString)
            do {
                _ = try await wrong.status()
                XCTFail("A wrong token must fail.")
            } catch APIError.unauthorized {}

            // An offline opt-out can still be pending when the app restarts.
            let suite = UUID().uuidString
            let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
            defer { defaults.removePersistentDomain(forName: suite) }
            let storage = LocalStorage(defaults: defaults)
            storage.removalPending = true
            let push = PushController(storage: storage)
            push.configure(client: wrong, preferences: Preferences())
            try await waitFor { push.status.contains("rejected") }
            XCTAssertTrue(push.removingRegistration)
            XCTAssertTrue(storage.removalPending)
            let relaunched = PushController(storage: storage)
            relaunched.configure(client: client, preferences: Preferences())
            try await waitFor { !storage.removalPending }
            XCTAssertFalse(relaunched.removingRegistration)
        }
    }
#endif
