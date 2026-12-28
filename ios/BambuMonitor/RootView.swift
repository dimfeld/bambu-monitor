import SwiftUI

struct RootView: View {
    @Bindable var monitor: Monitor
    @Environment(\.scenePhase) private var scene

    private var streamID: UUID? {
        scene == .active && monitor.client != nil ? monitor.connectionID : nil
    }

    private var cameraID: UUID? {
        guard monitor.link != .unauthorized, monitor.state?.camera.enabled != false else { return nil }
        if monitor.screen == .camera
            || (monitor.screen == .dashboard && monitor.preferences.preview
                && monitor.state != nil)
        {
            return streamID
        }
        return nil
    }

    var body: some View {
        TabView(selection: $monitor.screen) {
            Tab("Monitor", systemImage: "printer", value: Screen.dashboard) {
                Dashboard(monitor: monitor)
            }
            Tab("Camera", systemImage: "video", value: Screen.camera) {
                CameraView(monitor: monitor)
            }
            Tab("History", systemImage: "clock.arrow.circlepath", value: Screen.history) {
                HistoryView(monitor: monitor)
            }
            Tab("Settings", systemImage: "gearshape", value: Screen.settings) {
                SettingsView(monitor: monitor)
            }
        }
        .task(id: streamID) {
            if streamID != nil { await monitor.monitor() }
        }
        .task(id: cameraID) {
            if cameraID != nil, let client = monitor.client {
                await monitor.camera.watch(client)
            } else {
                monitor.camera.suspend()
            }
        }
        .task(id: scene) {
            if scene == .active { await monitor.watchNetwork() } else { monitor.suspend() }
        }
    }
}
