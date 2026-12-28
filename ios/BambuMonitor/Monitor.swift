import Foundation
import Network
import Observation
import UIKit

enum Screen: Hashable { case dashboard, camera, history, settings }

enum NotificationRoute: Equatable, Sendable {
    case dashboard
    case detail(Int64)

    init(userInfo: [AnyHashable: Any]) {
        if let number = userInfo["job_id"] as? NSNumber, number.int64Value > 0 {
            self = .detail(number.int64Value)
        } else {
            self = .dashboard
        }
    }
}

struct RetryDelay {
    private(set) var seconds = 1
    mutating func reset() { seconds = 1 }
    mutating func next() -> Duration {
        defer { seconds = min(seconds * 2, 30) }
        return .seconds(seconds)
    }
}

@Observable @MainActor
final class Monitor {
    private(set) var address: String
    private(set) var preferences: Preferences
    private(set) var state: PrinterState?
    private(set) var client: APIClient?
    private(set) var link: Link = .unconfigured
    private(set) var connectionID = UUID()
    private(set) var details: String?
    var screen = Screen.dashboard
    var historyPath: [Int64] = []
    let camera = CameraFeed()
    let push: PushController
    private let storage: LocalStorage
    private var lastCache = Date.distantPast

    init(storage: LocalStorage = LocalStorage()) {
        self.storage = storage
        push = PushController(storage: storage)
        address = storage.address
        preferences = storage.preferences
        state = storage.cached(for: address)
        if !address.isEmpty {
            do {
                if let token = try Keychain.read() {
                    client = try APIClient(address: address, token: token)
                    link = .connecting
                }
            } catch {
                details = error.localizedDescription
            }
        }
    }

    func launch() {
        push.observe()
        push.configure(client: client, preferences: preferences)
    }

    func save(address text: String, token input: String, preferences: Preferences) throws {
        let newAddress = text.trimmingCharacters(in: .whitespacesAndNewlines)
        let replacing = address != newAddress
        let token = input.trimmingCharacters(in: .whitespacesAndNewlines)
        // A saved token must never follow a change of server address.
        let secret = try token.isEmpty && !replacing ? (Keychain.read() ?? "") : token
        let updated = try APIClient(address: newAddress, token: secret)
        try Keychain.write(secret)
        if replacing {
            push.disconnect()
            state = nil
            historyPath = []
            camera.clear()
            storage.reset()
            lastCache = .distantPast
        }
        address = newAddress
        client = updated
        self.preferences = preferences
        storage.save(address: newAddress, preferences: preferences)
        push.configure(client: updated, preferences: preferences, requestAccess: true)
        reconnect()
    }

    func forget() throws {
        try Keychain.write(nil)
        push.disconnect()
        storage.reset()
        state = nil
        address = ""
        camera.clear()
        preferences = Preferences()
        client = nil
        historyPath = []
        link = .unconfigured
        details = nil
        connectionID = UUID()
    }

    func open(_ route: NotificationRoute) {
        switch route {
        case .dashboard: screen = .dashboard
        case .detail(let id):
            historyPath = [id]
            screen = .history
        }
    }

    func reconnect() {
        guard client != nil else { return }
        connectionID = UUID()
        details = nil
        link = .connecting
    }

    func watchNetwork() async {
        let paths = NWPathMonitor()
        let (stream, output) = AsyncStream<NWPath>.makeStream(bufferingPolicy: .bufferingNewest(1))
        paths.pathUpdateHandler = { output.yield($0) }
        paths.start(queue: DispatchQueue(label: "monitor.network"))
        defer { paths.cancel() }
        var previous: NWPath?
        for await path in stream {
            if let previous, previous != path, path.status == .satisfied, link != .unauthorized {
                reconnect()
            }
            previous = path
        }
    }

    func monitor() async {
        guard let client else { return }
        let id = connectionID
        var delay = RetryDelay()
        while !Task.isCancelled && id == connectionID {
            do {
                if link != .offline { link = .connecting }
                let initial = try await client.status()
                try Task.checkCancellation()
                guard id == connectionID else { return }
                accept(initial)
                let connected = Date()
                do {
                    try await client.events { [weak self] update in
                        guard let self, !Task.isCancelled, self.connectionID == id else { return }
                        self.accept(update)
                    }
                } catch {
                    if Date().timeIntervalSince(connected) > 20 { delay.reset() }
                    throw error
                }
            } catch {
                guard !Task.isCancelled, id == connectionID else { return }
                details = error.localizedDescription
                if (error as? APIError) == .unauthorized {
                    link = .unauthorized
                    return
                }
                link = .offline
                try? await Task.sleep(for: delay.next())
            }
        }
    }

    private func accept(_ update: PrinterState) {
        let important =
            state?.print.state != update.print.state || state?.print.jobId != update.print.jobId
            || state?.alerts != update.alerts
        let wasOnline = link == .online
        state = update
        link = .online
        details = nil
        if important || Date().timeIntervalSince(lastCache) > 10 {
            storage.cache(update, for: address)
            lastCache = .now
        }
        if !wasOnline { push.refreshRegistration() }
        push.update(update)
    }

    func suspend() {
        if let state { storage.cache(state, for: address) }
        if client != nil && link != .unauthorized { link = .connecting }
        camera.suspend()
    }
}

@Observable @MainActor
final class CameraFeed {
    private(set) var image: UIImage?
    private(set) var message: String?
    private(set) var running = false

    func clear() {
        image = nil
        suspend()
    }
    func suspend() {
        running = false
        message = nil
    }

    func watch(_ client: APIClient) async {
        var delay = RetryDelay()
        while !Task.isCancelled {
            do {
                message = image == nil ? "Connecting to camera" : "Reconnecting"
                try await client.camera { [weak self] data in
                    guard !Task.isCancelled, let self, let image = UIImage(data: data) else { return }
                    self.image = image
                    self.running = true
                    self.message = nil
                }
            } catch {
                guard !Task.isCancelled else { return }
                if running { delay.reset() }
                running = false
                if (error as? APIError) == .unauthorized {
                    message = "Check the API token"
                    return
                }
                message = "Camera unavailable. Retrying…"
                try? await Task.sleep(for: delay.next())
            }
        }
    }
}
