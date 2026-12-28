import ActivityKit
import SwiftUI
import WidgetKit

@main
struct PrintActivity: Widget {
    var body: some WidgetConfiguration {
        ActivityConfiguration(for: PrintAttributes.self) { context in
            LockScreen(context: context)
                .activityBackgroundTint(Color(red: 0.03, green: 0.13, blue: 0.14))
                .activitySystemActionForegroundColor(.white)
        } dynamicIsland: { context in
            let value = context.state
            let color = value.color(stale: context.isStale)
            return DynamicIsland {
                DynamicIslandExpandedRegion(.leading) {
                    Label(context.attributes.printerName, systemImage: "printer.fill")
                        .font(.headline).lineLimit(1)
                }
                DynamicIslandExpandedRegion(.trailing) {
                    Text(value.percent).font(.title2.bold()).foregroundStyle(color)
                }
                DynamicIslandExpandedRegion(.bottom) {
                    VStack(spacing: 8) {
                        if let progress = value.progress {
                            ProgressView(value: Double(progress), total: 100).tint(color)
                        }
                        HStack {
                            Text(value.title(stale: context.isStale)).foregroundStyle(color)
                            Spacer()
                            RemainingTime(value: value, stale: context.isStale)
                        }.font(.subheadline.weight(.medium))
                    }
                }
            } compactLeading: {
                Image(systemName: value.symbol(stale: context.isStale)).foregroundStyle(color)
            } compactTrailing: {
                Text(value.percent).monospacedDigit().font(.caption.bold()).foregroundStyle(color)
            } minimal: {
                Image(systemName: value.symbol(stale: context.isStale)).foregroundStyle(color)
            }.keylineTint(color)
        }
    }
}

extension PrintAttributes.ContentState {
    fileprivate var percent: String { progress.map { "\($0)%" } ?? "—" }
    fileprivate func color(stale: Bool) -> Color {
        if stale || !connected { return .gray }
        if state == .failed { return .red }
        return needsAttention || state == .paused ? .orange : .mint
    }
    fileprivate func title(stale: Bool) -> String {
        if stale || !connected { return "Out of date" }
        if needsAttention && state == .paused { return "Paused · Check printer" }
        if needsAttention && state.active { return "Check printer" }
        return state.label
    }
    fileprivate func symbol(stale: Bool) -> String {
        if stale || !connected { return "wifi.slash" }
        return needsAttention ? "exclamationmark.triangle.fill" : state.symbol
    }
}

private struct RemainingTime: View {
    let value: PrintAttributes.ContentState
    let stale: Bool
    var body: some View {
        let now = Date()
        if !stale && value.connected && value.state.active && value.state != .paused,
            let end = value.finish, end > now
        {
            Text(timerInterval: now...end, countsDown: true)
                .monospacedDigit().multilineTextAlignment(.trailing)
                .frame(maxWidth: 100, alignment: .trailing)
        } else if !stale && value.connected && value.state == .paused,
            let seconds = value.remainingSeconds
        {
            Text("\(seconds.asDuration) left").monospacedDigit()
        }
    }
}

private struct LockScreen: View {
    let context: ActivityViewContext<PrintAttributes>
    var body: some View {
        let value = context.state
        let color = value.color(stale: context.isStale)
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Label(context.attributes.printerName, systemImage: "printer.fill")
                    .font(.headline).lineLimit(1)
                Spacer()
                Text(value.percent).font(.title2.bold()).monospacedDigit().foregroundStyle(color)
            }
            if let name = context.attributes.filename {
                Text(name).font(.subheadline).foregroundStyle(.white.opacity(0.8)).lineLimit(1)
            }
            if let progress = value.progress {
                ProgressView(value: Double(progress), total: 100).tint(color)
            }
            HStack {
                Label(value.title(stale: context.isStale), systemImage: value.symbol(stale: context.isStale))
                    .foregroundStyle(color)
                Spacer()
                RemainingTime(value: value, stale: context.isStale)
            }.font(.subheadline.weight(.semibold))
        }.foregroundStyle(.white).padding()
    }
}
