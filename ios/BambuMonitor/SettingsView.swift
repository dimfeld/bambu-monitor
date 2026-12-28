import SwiftUI

struct SettingsView: View {
    let monitor: Monitor
    @State private var address = ""
    @State private var token = ""
    @State private var prefs = Preferences()
    @State private var error: String?
    @State private var confirmForget = false

    private var changed: Bool {
        address != monitor.address || !token.isEmpty || prefs != monitor.preferences
    }
    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("https://monitor.example.net", text: $address)
                        .keyboardType(.URL).textInputAutocapitalization(.never).autocorrectionDisabled()
                        .accessibilityLabel("Server URL")
                    SecureField(
                        monitor.client == nil || address != monitor.address
                            ? "API token" : "Keep saved token",
                        text: $token
                    )
                    .textInputAutocapitalization(.never).autocorrectionDisabled()
                    .accessibilityLabel("API token")
                    if let error { Text(error).foregroundStyle(.red) }
                } header: {
                    Text("Server")
                } footer: {
                    Text(
                        "Enter the base URL and the server API token. Keep the printer access code on the server."
                    )
                }
                Section("Camera") {
                    Toggle("Preview on dashboard", isOn: $prefs.preview)
                }
                Section {
                    Toggle("Print alerts", isOn: $prefs.notifications)
                    if prefs.notifications {
                        Toggle("Print completed", isOn: $prefs.completed)
                        Toggle("Print failed", isOn: $prefs.failed)
                        Toggle("Check filament", isOn: $prefs.filament)
                        Toggle("Unexpected pause", isOn: $prefs.paused)
                        Toggle("Print started", isOn: $prefs.started)
                        Button("Send test notification") { Task { await monitor.push.test() } }
                            .disabled(changed || !monitor.push.registered)
                    }
                    Toggle("Live Activities", isOn: $prefs.liveActivities)
                } header: {
                    Text("Notifications")
                } footer: {
                    VStack(alignment: .leading, spacing: 6) {
                        Text(
                            "Live Activities show the current print on the Lock Screen. Remote updates require APNs."
                        )
                        if prefs.needsRegistration || monitor.push.removingRegistration {
                            Text(changed ? "Save to apply changes." : monitor.push.status)
                            if let note = monitor.push.activityStatus { Text(note) }
                        }
                    }
                }
                if monitor.client != nil {
                    Section("Connection") {
                        LabeledContent("Status", value: monitor.link.display(monitor.state).text)
                        if let info = monitor.state {
                            LabeledContent("Revision", value: String(info.revision))
                            if let date = info.lastUpdateAt {
                                LabeledContent(
                                    "Last report", value: date.formatted(date: .abbreviated, time: .standard))
                            }
                            LabeledContent(
                                "Camera",
                                value: info.camera.enabled
                                    ? (info.camera.available ? "Enabled" : "Unavailable") : "Disabled")
                        }
                        if let details = monitor.details {
                            Text(details).font(.footnote).foregroundStyle(.secondary)
                        }
                        Button("Reconnect") { monitor.reconnect() }.disabled(changed)
                    }
                    Section {
                        Button("Forget server", role: .destructive) { confirmForget = true }
                    }
                }
            }
            .navigationTitle("Settings")
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Save") {
                        do {
                            try monitor.save(address: address, token: token, preferences: prefs)
                            token = ""
                            error = nil
                            monitor.screen = .dashboard
                        } catch { self.error = error.localizedDescription }
                    }.disabled(!changed || address.isEmpty)
                }
            }
            .onAppear { reset() }
            .onDisappear { token = "" }
            .confirmationDialog(
                "Remove the saved token and cached data?", isPresented: $confirmForget,
                titleVisibility: .visible
            ) {
                Button("Forget server", role: .destructive) {
                    do {
                        try monitor.forget()
                        reset()
                    } catch { self.error = error.localizedDescription }
                }
            }
        }
    }

    private func reset() {
        address = monitor.address
        prefs = monitor.preferences
        token = ""
        error = nil
    }
}
