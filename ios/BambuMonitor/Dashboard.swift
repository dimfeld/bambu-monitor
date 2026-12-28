import SwiftUI

extension PrintPhase {
    var tint: Color {
        switch self {
        case .paused: .orange
        case .failed: .red
        case .idle, .unknown, .cancelled: .secondary
        default: .accentColor
        }
    }
}

struct Dashboard: View {
    let monitor: Monitor

    var body: some View {
        Group {
            if monitor.client == nil {
                WelcomeView(monitor: monitor)
            } else if let snapshot = monitor.state {
                ScrollView {
                    VStack(alignment: .leading, spacing: 16) {
                        header(snapshot)
                        AlertsView(alerts: snapshot.alerts)
                        VStack(spacing: 0) {
                            if monitor.preferences.preview && snapshot.camera.enabled {
                                Button {
                                    monitor.screen = .camera
                                } label: {
                                    CameraPreview(feed: monitor.camera, demo: snapshot.printerId == "mock-a1")
                                }
                                .accessibilityLabel("Open full-screen camera")
                                .buttonStyle(.plain)
                            }
                            PrintCard(print: snapshot.print).padding(18)
                        }
                        .background(
                            Color(.secondarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: 24)
                        )
                        .clipShape(RoundedRectangle(cornerRadius: 24))
                        TemperatureCard(temperatures: snapshot.temperatures)
                        if let date = snapshot.lastUpdateAt {
                            HStack(spacing: 4) {
                                Image(systemName: "clock")
                                Text("Updated")
                                Text(date, style: .relative)
                                Text("ago")
                            }
                            .font(.caption).foregroundStyle(.secondary)
                            .frame(maxWidth: .infinity)
                        }
                    }
                    .padding(.horizontal, 16).padding(.top, 12).padding(.bottom, 28)
                    .frame(maxWidth: 650).frame(maxWidth: .infinity)
                }.refreshable { monitor.reconnect() }
            } else {
                ContentUnavailableView {
                    Label(monitor.link.display(nil).text, systemImage: "antenna.radiowaves.left.and.right")
                } description: {
                    Text(monitor.details ?? "Waiting for the first status report.")
                } actions: {
                    Button("Try again") { monitor.reconnect() }
                    Button("Settings") { monitor.screen = .settings }
                }
            }
        }
        .background(Color(.systemGroupedBackground))
    }

    private func header(_ snapshot: PrinterState) -> some View {
        TimelineView(.periodic(from: .now, by: 15)) { clock in
            let connection = monitor.link.display(snapshot, at: clock.date)
            VStack(alignment: .leading, spacing: 12) {
                HStack {
                    Text(snapshot.printerName)
                        .font(.system(.title, design: .rounded, weight: .bold))
                        .lineLimit(2).minimumScaleFactor(0.78)
                    Spacer()
                    if connection.fresh {
                        Label {
                            Text("Connected").font(.caption.weight(.semibold))
                        } icon: {
                            Circle().frame(width: 7, height: 7)
                        }
                        .foregroundStyle(Color.accentColor)
                        .padding(.horizontal, 10).padding(.vertical, 7)
                        .background(Color.accentColor.opacity(0.11), in: Capsule())
                    }
                }
                if !connection.fresh {
                    HStack(spacing: 10) {
                        Image(systemName: "exclamationmark.circle.fill").foregroundStyle(.orange)
                        VStack(alignment: .leading, spacing: 3) {
                            Text(connection.text).font(.subheadline.bold())
                            if let at = snapshot.lastUpdateAt {
                                Text("Last data \(at.formatted(date:.abbreviated,time:.standard))")
                                    .font(.caption).foregroundStyle(.secondary)
                            }
                        }
                        Spacer()
                        Button("Settings") { monitor.screen = .settings }.font(.callout)
                    }
                    .padding(12)
                    .background(Color.orange.opacity(0.12), in: RoundedRectangle(cornerRadius: 16))
                }
            }
        }
    }
}

private struct WelcomeView: View {
    let monitor: Monitor
    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 24) {
                Spacer(minLength: 36)
                Image(systemName: "square.3.layers.3d")
                    .font(.system(size: 44, weight: .medium)).foregroundStyle(.mint)
                    .frame(width: 88, height: 88)
                    .background(
                        Color(red: 0.02, green: 0.19, blue: 0.19).gradient,
                        in: RoundedRectangle(cornerRadius: 24))
                VStack(alignment: .leading, spacing: 10) {
                    Text("Bambu Monitor").font(.system(.largeTitle, design: .rounded, weight: .bold))
                    Text("View your A1 camera, track print progress and review past jobs.")
                        .font(.title3).foregroundStyle(.secondary)
                }
                VStack(alignment: .leading, spacing: 18) {
                    Label("Connect to your monitor server.", systemImage: "server.rack")
                    Label("Enter the server URL and API token.", systemImage: "key")
                    Label("Choose which alerts to receive.", systemImage: "bell")
                }.foregroundStyle(.primary).labelStyle(.titleAndIcon)
                if let error = monitor.details { Text(error).foregroundStyle(.red) }
                Button {
                    monitor.screen = .settings
                } label: {
                    Text("Set up server").frame(maxWidth: .infinity)
                }.buttonStyle(.borderedProminent).controlSize(.large)
            }.frame(maxWidth: 480).padding(24)
        }.frame(maxWidth: .infinity)
    }
}

private struct AlertsView: View {
    let alerts: Alerts
    var body: some View {
        if alerts.filamentRequired || !alerts.activeErrors.isEmpty || !alerts.warnings.isEmpty {
            VStack(alignment: .leading, spacing: 7) {
                if alerts.filamentRequired {
                    Label("Check the filament", systemImage: "exclamationmark.triangle.fill")
                }
                ForEach(alerts.activeErrors, id: \.self) { message in
                    Label(message, systemImage: "exclamationmark.octagon.fill").foregroundStyle(.red)
                }
                ForEach(alerts.warnings, id: \.self) { warning in
                    Label(warning, systemImage: "exclamationmark.triangle")
                }
            }
            .font(.subheadline.weight(.medium))
            .frame(maxWidth: .infinity, alignment: .leading).padding()
            .background(.orange.opacity(0.12), in: RoundedRectangle(cornerRadius: 16))
        }
    }
}

struct PrintCard: View {
    let print: PrintInfo
    @Environment(\.dynamicTypeSize) private var type

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            if print.state == .idle {
                Label("Printer idle", systemImage: "moon").font(.title3.bold())
                Text("Waiting for a print.").foregroundStyle(.secondary)
            } else {
                if let name = print.filename {
                    Text(name).font(.headline).lineLimit(2).truncationMode(.middle)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                HStack(alignment: .center) {
                    Text(print.progressPercent.map { "\($0)%" } ?? "—")
                        .font(.system(.largeTitle, design: .rounded, weight: .bold))
                        .monospacedDigit().contentTransition(.numericText())
                    Spacer()
                    Label(print.title, systemImage: print.state.symbol)
                        .font(.subheadline.weight(.semibold)).foregroundStyle(print.state.tint)
                }
                if let value = print.progressPercent {
                    ProgressView(value: Double(value), total: 100).tint(print.state.tint)
                        .scaleEffect(x: 1, y: 1.6).padding(.vertical, 3)
                }
                let layout =
                    type.isAccessibilitySize
                    ? AnyLayout(VStackLayout(alignment: .leading, spacing: 12))
                    : AnyLayout(HStackLayout(alignment: .top, spacing: 8))
                layout {
                    metric(
                        "Remaining", print.state.terminal ? "—" : print.remainingSeconds?.asDuration ?? "—")
                    metric(
                        "Finish",
                        print.estimatedCompletionAt?.formatted(date: .omitted, time: .shortened) ?? "—")
                    metric("Layer", print.layerText)
                }.padding(.top, 3)
            }
        }.frame(maxWidth: .infinity, alignment: .leading)
    }

    private func metric(_ title: String, _ value: String) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title).font(.caption).foregroundStyle(.secondary)
            Text(value).font(.system(.body, design: .rounded, weight: .semibold))
                .monospacedDigit().lineLimit(1).minimumScaleFactor(0.65)
        }.frame(maxWidth: .infinity, alignment: .leading).accessibilityElement(children: .combine)
    }
}

struct TemperatureCard: View {
    let temperatures: Temperatures
    @Environment(\.dynamicTypeSize) private var type
    var body: some View {
        let layout =
            type.isAccessibilitySize
            ? AnyLayout(VStackLayout(alignment: .leading))
            : AnyLayout(HStackLayout(spacing: 16))
        layout {
            temperature("Nozzle", "thermometer.medium", temperatures.nozzleActual, temperatures.nozzleTarget)
            Divider()
            temperature(
                "Bed", "square.3.layers.3d.bottom.filled", temperatures.bedActual, temperatures.bedTarget)
        }
        .fixedSize(horizontal: false, vertical: true)
        .padding(18).background(
            Color(.secondarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: 20))
    }

    private func temperature(_ title: String, _ icon: String, _ value: Double?, _ target: Double?)
        -> some View
    {
        VStack(alignment: .leading, spacing: 8) {
            Label(title, systemImage: icon).font(.subheadline.weight(.medium)).foregroundStyle(.secondary)
            HStack(alignment: .firstTextBaseline, spacing: 4) {
                Text(value.map { "\(Int($0.rounded()))°" } ?? "—").font(
                    .system(.title2, design: .rounded, weight: .bold))
                Text(target.map { "/ \(Int($0.rounded()))°C" } ?? "/ —").font(.subheadline).foregroundStyle(
                    .secondary)
            }.monospacedDigit().lineLimit(1).minimumScaleFactor(0.7)
        }.frame(maxWidth: .infinity, alignment: .leading).accessibilityElement(children: .combine)
    }
}

#Preview("Active print") {
    VStack(spacing: 16) {
        PrintCard(
            print: PrintInfo(
                filename: "Helix planter.3mf", state: .printing, progressPercent: 48,
                currentLayer: 144, totalLayers: 300, remainingSeconds: 3120,
                estimatedCompletionAt: .now.addingTimeInterval(3120)))
        TemperatureCard(
            temperatures: Temperatures(nozzleActual: 219.8, nozzleTarget: 220, bedActual: 59.7, bedTarget: 60)
        )
    }.padding()
}
