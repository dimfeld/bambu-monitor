import Foundation

enum Connection: String, Codable, Sendable {
    case connecting, connected, disconnected, stale
    case authenticationFailed = "authentication_failed"

    var title: String {
        switch self {
        case .connected: "Connected"
        case .connecting: "Connecting to printer"
        case .disconnected: "Printer offline"
        case .stale: "No recent printer data"
        case .authenticationFailed: "Printer rejected the access code"
        }
    }
}

struct PrintInfo: Codable, Equatable, Sendable {
    var jobId: Int64?
    var printerJobId: String?
    var filename: String?
    var state: PrintPhase = .unknown
    var rawState: String?
    var progressPercent: Int?
    var currentLayer: Int?
    var totalLayers: Int?
    var remainingSeconds: Int?
    var estimatedCompletionAt: Date?
    var startedAt: Date?

    var title: String {
        if state == .unknown, let rawState, !rawState.isEmpty { return rawState }
        return state.label
    }

    var layerText: String {
        guard let currentLayer else { return "—" }
        if let totalLayers { return "\(currentLayer) / \(totalLayers)" }
        return "\(currentLayer)"
    }
}

struct Temperatures: Codable, Equatable, Sendable {
    var nozzleActual: Double?
    var nozzleTarget: Double?
    var bedActual: Double?
    var bedTarget: Double?
}

struct Alerts: Codable, Equatable, Sendable {
    var activeErrors: [String] = []
    var warnings: [String] = []
    var stage: Int?
    var filamentRequired = false
}

struct CameraStatus: Codable, Equatable, Sendable {
    var enabled: Bool
    var available: Bool
}

struct PrinterState: Codable, Equatable, Sendable {
    var printerId: String
    var printerName: String
    var connectionState: Connection
    var lastUpdateAt: Date?
    var revision: UInt64
    var print: PrintInfo
    var temperatures: Temperatures
    var alerts: Alerts
    var camera: CameraStatus

    var activityContent: PrintAttributes.ContentState {
        .init(
            state: print.state, progress: print.progressPercent,
            eta: print.estimatedCompletionAt.map { Int64($0.timeIntervalSince1970) },
            remainingSeconds: print.remainingSeconds,
            needsAttention: alerts.filamentRequired || !alerts.activeErrors.isEmpty || print.state == .failed,
            connected: connectionState == .connected)
    }
}

enum Link: Equatable {
    case unconfigured, connecting, online, offline, unauthorized

    func display(_ state: PrinterState?, at now: Date = .now) -> (text: String, fresh: Bool) {
        switch self {
        case .unconfigured: return ("Set up the server", false)
        case .connecting: return ("Connecting to server", false)
        case .offline: return ("Server offline", false)
        case .unauthorized: return ("Check the API token", false)
        case .online:
            guard let state else { return ("Waiting for printer", false) }
            if state.connectionState == .connected {
                guard let last = state.lastUpdateAt, now.timeIntervalSince(last) < 120 else {
                    return (Connection.stale.title, false)
                }
                return (Connection.connected.title, true)
            }
            return (state.connectionState.title, false)
        }
    }
}

struct Job: Codable, Equatable, Identifiable, Sendable {
    let id: Int64
    let printerJobId: String?
    let filename: String?
    let firstSeenAt: Date
    let startedAt: Date?
    let endedAt: Date?
    let outcome: PrintPhase?
    let progressPercent: Int?
    let totalLayers: Int?
    let durationSeconds: Int?
    let errors: [String]

    var name: String { filename ?? "Print \(id)" }
    var result: String { outcome?.label ?? "In progress" }
}

struct HistoryPage: Decodable, Sendable {
    let jobs: [Job]
    let nextBefore: Int64?
}

struct JobDetail: Decodable, Sendable {
    struct Event: Decodable, Identifiable, Sendable {
        let id: Int64
        let kind: String
        let at: Date
        var title: String {
            kind.replacingOccurrences(of: "_", with: " ").capitalized
        }
    }
    let job: Job
    let events: [Event]
}

struct Preferences: Codable, Equatable, Sendable {
    var notifications = false
    var completed = true
    var failed = true
    var filament = true
    var paused = true
    var started = false
    var liveActivities = false
    var preview = true

    var needsRegistration: Bool { notifications || liveActivities }

    var remote: [String: Bool] {
        [
            "completed": notifications && completed, "failed": notifications && failed,
            "filament": notifications && filament, "paused": notifications && paused,
            "started": notifications && started, "live_activities": liveActivities,
        ]
    }
}

extension Int {
    var asDuration: String {
        let seconds = Swift.max(0, self)
        if seconds < 60 { return "\(seconds)s" }
        if seconds < 3600 { return "\(seconds / 60)m" }
        return "\(seconds / 3600)h \(seconds % 3600 / 60)m"
    }
}

enum APIJSON {
    static func decoder() -> JSONDecoder {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        decoder.dateDecodingStrategy = .custom { input in
            let container = try input.singleValueContainer()
            let value = try container.decode(String.self)
            if let date = try? Date.ISO8601FormatStyle(includingFractionalSeconds: true).parse(value) {
                return date
            }
            return try Date.ISO8601FormatStyle().parse(value)
        }
        return decoder
    }
}
