import ActivityKit
import Foundation

enum PrintPhase: String, Codable, Hashable, Sendable {
    case unknown, idle, preparing, printing, paused, completed, failed, cancelled

    var active: Bool {
        self == .preparing || self == .printing || self == .paused
    }

    var terminal: Bool {
        self == .completed || self == .failed || self == .cancelled
    }

    var label: String {
        switch self {
        case .unknown: "Unknown"
        case .idle: "Idle"
        case .preparing: "Preparing"
        case .printing: "Printing"
        case .paused: "Paused"
        case .completed: "Complete"
        case .failed: "Failed"
        case .cancelled: "Cancelled"
        }
    }

    var symbol: String {
        switch self {
        case .unknown: "questionmark.circle"
        case .idle: "moon"
        case .preparing: "flame"
        case .printing: "square.3.layers.3d"
        case .paused: "pause.circle.fill"
        case .completed: "checkmark.circle.fill"
        case .failed: "exclamationmark.triangle.fill"
        case .cancelled: "xmark.circle"
        }
    }
}

struct PrintAttributes: ActivityAttributes, Sendable {
    struct ContentState: Codable, Hashable, Sendable {
        let state: PrintPhase
        let progress: Int?
        let eta: Int64?
        let remainingSeconds: Int?
        let needsAttention: Bool
        let connected: Bool

        var finish: Date? { eta.map { Date(timeIntervalSince1970: Double($0)) } }
    }

    let printerName: String
    let jobID: Int64
    let filename: String?
}

extension Int {
    var asDuration: String {
        let seconds = Swift.max(0, self)
        if seconds < 60 { return "\(seconds)s" }
        if seconds < 3600 { return "\(seconds / 60)m" }
        return "\(seconds / 3600)h \(seconds % 3600 / 60)m"
    }
}
