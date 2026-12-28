import SwiftUI

@Observable @MainActor
private final class History {
    private(set) var jobs: [Job] = []
    private(set) var before: Int64?
    private(set) var loading = false
    private(set) var error: String?
    private var server: URL?
    private var request = UUID()

    func load(_ client: APIClient?, more: Bool = false) async {
        if server != client?.base {
            server = client?.base
            jobs = []
            before = nil
        }
        guard let client else { return }
        let id = UUID()
        request = id
        loading = true
        error = nil
        defer { if id == request { loading = false } }
        do {
            let page = try await client.history(before: more ? before : nil)
            guard id == request, !Task.isCancelled else { return }
            jobs = more ? jobs + page.jobs : page.jobs
            before = page.nextBefore
        } catch {
            if id == request, !Task.isCancelled { self.error = error.localizedDescription }
        }
    }
}

struct HistoryView: View {
    @Bindable var monitor: Monitor
    @State private var history = History()

    var body: some View {
        NavigationStack(path: $monitor.historyPath) {
            List {
                ForEach(history.jobs) { job in
                    NavigationLink(value: job.id) { JobRow(job: job) }
                }
                if let error = history.error, !history.jobs.isEmpty {
                    Text(error).foregroundStyle(.secondary)
                }
                if history.before != nil, !history.jobs.isEmpty {
                    Button("Load older prints") {
                        Task { await history.load(monitor.client, more: true) }
                    }.disabled(history.loading)
                }
            }
            .overlay {
                if history.jobs.isEmpty {
                    if monitor.client == nil {
                        ContentUnavailableView("Set up the server first", systemImage: "server.rack")
                    } else if history.loading {
                        ProgressView()
                    } else if let error = history.error {
                        ContentUnavailableView {
                            Label("History unavailable", systemImage: "wifi.slash")
                        } description: {
                            Text(error)
                        } actions: {
                            Button("Try again") { Task { await history.load(monitor.client) } }
                        }
                    } else {
                        ContentUnavailableView(
                            "No prints yet", systemImage: "square.3.layers.3d",
                            description: Text("New prints will appear here."))
                    }
                }
            }
            .navigationTitle("History")
            .navigationDestination(for: Int64.self) { id in
                JobView(monitor: monitor, id: id)
            }
            .refreshable { await history.load(monitor.client) }
            .task(id: monitor.connectionID) { await history.load(monitor.client) }
            .onChange(of: monitor.state?.print.state) {
                if monitor.screen == .history { Task { await history.load(monitor.client) } }
            }
        }
    }
}

private struct JobRow: View {
    let job: Job
    var body: some View {
        HStack(spacing: 14) {
            let phase = job.outcome ?? .printing
            Image(systemName: phase.symbol)
                .font(.title3).foregroundStyle(phase.tint)
                .frame(width: 40, height: 40)
                .background(phase.tint.opacity(0.10), in: RoundedRectangle(cornerRadius: 12))
            VStack(alignment: .leading, spacing: 5) {
                Text(job.name).font(.headline).lineLimit(2).truncationMode(.middle)
                HStack {
                    Text(job.result).foregroundStyle(phase.tint)
                    if let seconds = job.durationSeconds { Text(seconds.asDuration) }
                }.font(.subheadline)
                Text((job.endedAt ?? job.firstSeenAt).formatted(date: .abbreviated, time: .shortened))
                    .font(.caption).foregroundStyle(.secondary)
                if let error = job.errors.last { Text(error).font(.caption).foregroundStyle(.red) }
            }
        }.padding(.vertical, 6)
    }
}

private struct JobView: View {
    let monitor: Monitor
    let id: Int64
    @State private var detail: JobDetail?
    @State private var message: String?

    var body: some View {
        List {
            if let detail {
                let job = detail.job
                Section { JobRow(job: job) }
                Section("Print details") {
                    date("Started", job.startedAt)
                    if job.startedAt == nil { date("First seen", job.firstSeenAt) }
                    date("Ended", job.endedAt)
                    LabeledContent("Duration", value: job.durationSeconds?.asDuration ?? "—")
                    LabeledContent("Progress", value: job.progressPercent.map { "\($0)%" } ?? "—")
                    LabeledContent("Total layers", value: job.totalLayers.map(String.init) ?? "—")
                    if let key = job.printerJobId { LabeledContent("Printer job ID", value: key) }
                }
                if !job.errors.isEmpty {
                    Section("Errors") {
                        ForEach(job.errors, id: \.self) { Text($0).foregroundStyle(.red) }
                    }
                }
                Section("Events") {
                    ForEach(detail.events) { event in
                        LabeledContent(
                            event.title, value: event.at.formatted(date: .omitted, time: .standard))
                    }
                }
            }
            if let message { Text(message).foregroundStyle(.secondary) }
        }
        .navigationTitle("Print details").navigationBarTitleDisplayMode(.inline)
        .overlay { if detail == nil && message == nil { ProgressView() } }
        .task(id: monitor.connectionID) { await load() }
        .refreshable { await load() }
    }

    private func load() async {
        do {
            guard let client = monitor.client else {
                message = "Set up the server first."
                return
            }
            detail = try await client.job(id)
            message = nil
        } catch { if !Task.isCancelled { message = error.localizedDescription } }
    }

    private func date(_ label: String, _ date: Date?) -> some View {
        LabeledContent(label, value: date?.formatted(date: .abbreviated, time: .standard) ?? "—")
    }
}

#Preview("Completed print") {
    List {
        JobRow(
            job: Job(
                id: 1, printerJobId: nil, filename: "Helix planter.3mf", firstSeenAt: .now,
                startedAt: .now, endedAt: .now, outcome: .completed, progressPercent: 100, totalLayers: 300,
                durationSeconds: 6320, errors: []))
    }
}
