@preconcurrency import ActivityKit
import Observation
import UIKit
import UserNotifications

extension Data {
    fileprivate var hex: String { map { String(format: "%02x", $0) }.joined() }
}

@Observable @MainActor
final class PushController {
    private typealias Live = Activity<PrintAttributes>

    private let storage: LocalStorage
    private let device: String
    private let environment: String
    private var client: APIClient?
    private var preferences = Preferences()
    private var deviceToken: String?
    private var startToken: String?
    private var activityTokens: [String: String] = [:]
    private var watched: [String: [Task<Void, Never>]] = [:]
    private var observers: [Task<Void, Never>] = []
    private var registration: Task<Void, Never>?
    private var updateTask: Task<Void, Never>?
    private var lastContent: PrintAttributes.ContentState?
    private var lastRefresh = Date.distantPast
    private(set) var status = "Notifications are off."
    private(set) var activityStatus: String?
    private(set) var registered = false

    init(storage: LocalStorage) {
        self.storage = storage
        device = storage.deviceID
        environment = Bundle.main.object(forInfoDictionaryKey: "PushEnvironment") as? String ?? "sandbox"
    }

    func observe() {
        guard observers.isEmpty else { return }
        startToken = Live.pushToStartToken?.hex
        for live in Live.activities { watch(live) }
        observers = [
            Task { [weak self] in
                for await token in Live.pushToStartTokenUpdates {
                    guard let self else { return }
                    self.startToken = token.hex
                    self.refreshRegistration()
                }
            },
            Task { [weak self] in
                for await activity in Live.activityUpdates {
                    guard let self else { return }
                    self.watch(activity)
                }
            },
            Task { [weak self] in
                for await _ in ActivityAuthorizationInfo().activityEnablementUpdates {
                    self?.refreshRegistration()
                }
            },
        ]
    }

    func configure(client: APIClient?, preferences: Preferences, requestAccess: Bool = false) {
        let wasEnabled = self.preferences.notifications || self.preferences.liveActivities
        let stopActivities = self.preferences.liveActivities && !preferences.liveActivities
        self.client = client
        self.preferences = preferences
        registered = false
        registration?.cancel()
        if stopActivities { endAll() }
        guard let client else { return }
        if !preferences.notifications && !preferences.liveActivities {
            status = "Notifications are off."
            if wasEnabled {
                registration = Task {
                    do { try await client.unregister(device: device) } catch {
                        if !Task.isCancelled { status = "Could not unregister. Check the server connection." }
                    }
                }
            }
            return
        }
        status = "Registering this iPhone…"
        registration = Task {
            if preferences.notifications && requestAccess {
                do {
                    let allowed = try await UNUserNotificationCenter.current()
                        .requestAuthorization(options: [.alert, .sound, .badge])
                    if !allowed { status = "Allow notifications in iPhone Settings." }
                } catch { status = error.localizedDescription }
            }
            guard !Task.isCancelled else { return }
            UIApplication.shared.registerForRemoteNotifications()
            if deviceToken != nil { refreshRegistration() }
        }
    }

    func received(_ token: Data) {
        deviceToken = token.hex
        refreshRegistration()
    }

    func failed(_ error: Error) {
        registered = false
        status = error.localizedDescription
    }

    func refreshRegistration() {
        guard let client, let deviceToken, preferences.notifications || preferences.liveActivities else {
            return
        }
        registration?.cancel()
        let allowLive = preferences.liveActivities && ActivityAuthorizationInfo().areActivitiesEnabled
        registration = Task {
            var delay = RetryDelay()
            while !Task.isCancelled {
                do {
                    let enabled = try await client.register(
                        id: device, deviceToken: deviceToken, environment: environment,
                        preferences: preferences, startToken: allowLive ? startToken : nil)
                    try Task.checkCancellation()
                    registered = enabled
                    if !enabled {
                        status = "APNs is off on the server."
                        return
                    }
                    let settings = await UNUserNotificationCenter.current().notificationSettings()
                    guard !Task.isCancelled else { return }
                    status =
                        preferences.notifications && settings.authorizationStatus != .authorized
                        ? "Allow notifications in iPhone Settings." : "Registered for APNs (\(environment))."
                    if allowLive {
                        for activity in Live.activities {
                            watch(activity)
                            if let token = activityTokens[activity.id] ?? activity.pushToken?.hex {
                                try await client.register(
                                    activity: activity.id, token: token,
                                    job: activity.attributes.jobID, device: device)
                            }
                        }
                    }
                    return
                } catch {
                    guard !Task.isCancelled else { return }
                    status = error.localizedDescription
                    if let api = error as? APIError, api == .unauthorized || api == .status(400) { return }
                    try? await Task.sleep(for: delay.next())
                }
            }
        }
    }

    func test() async {
        guard registered, let client else { return }
        do {
            try await client.testPush(device: device)
            status = "The server queued a test notification."
        } catch { status = error.localizedDescription }
    }

    func disconnect() {
        registration?.cancel()
        if let client, preferences.notifications || preferences.liveActivities {
            Task { [device] in try? await client.unregister(device: device) }
        }
        endAll()
        client = nil
        registered = false
        status = "Notifications are off."
        preferences = Preferences()
    }

    private func watch(_ activity: Live) {
        let id = activity.id
        guard watched[id] == nil else { return }
        let job = activity.attributes.jobID
        if let token = activity.pushToken {
            activityTokens[id] = token.hex
            refreshRegistration()
        }
        watched[id] = [
            Task { [weak self] in
                for await token in activity.pushTokenUpdates {
                    guard let self, !Task.isCancelled else { return }
                    self.activityTokens[id] = token.hex
                    self.refreshRegistration()
                }
            },
            Task { [weak self] in
                for await state in activity.activityStateUpdates {
                    guard let self, !Task.isCancelled else { return }
                    if state == .ended || state == .dismissed {
                        if state == .dismissed { self.storage.defaults.set(job, forKey: "dismissedJob") }
                        self.activityTokens.removeValue(forKey: id)
                        if let client = self.client {
                            try? await client.unregister(activity: id, device: self.device)
                        }
                        for task in self.watched.removeValue(forKey: id) ?? [] { task.cancel() }
                        return
                    }
                }
            },
        ]
    }

    private func endAll() {
        updateTask?.cancel()
        lastContent = nil
        for live in Live.activities {
            Task { await live.end(nil, dismissalPolicy: .immediate) }
        }
        activityStatus = nil
    }

    func update(_ snapshot: PrinterState) {
        guard preferences.liveActivities else { return }
        guard ActivityAuthorizationInfo().areActivitiesEnabled else {
            activityStatus = "Allow Live Activities in iPhone Settings."
            return
        }
        let value = snapshot.activityContent
        let id = snapshot.print.jobId
        let existing = Live.activities.filter { $0.activityState == .active || $0.activityState == .stale }
        let matching = existing.first { $0.attributes.jobID == id }
        let content = ActivityContent(state: value, staleDate: .now.addingTimeInterval(900))
        guard value.connected, value.state != .unknown else { return }
        for old in existing where old.attributes.jobID != id {
            Task { await old.end(nil, dismissalPolicy: .immediate) }
        }
        if let matching {
            watch(matching)
            guard lastContent != value || Date().timeIntervalSince(lastRefresh) >= 600 else { return }
            updateTask?.cancel()
            updateTask = Task {
                if value.state.terminal {
                    await matching.end(content, dismissalPolicy: .after(.now.addingTimeInterval(900)))
                } else {
                    await matching.update(content)
                }
            }
        } else if let id, value.state.active, UIApplication.shared.applicationState == .active {
            guard storage.defaults.object(forKey: "dismissedJob") as? Int64 != id else { return }
            // A dismissal can happen while the app is suspended. Do not start
            // the same activity again until the prior eight-hour limit passes.
            if storage.defaults.object(forKey: "lastActivity") as? Int64 == id,
                let start = storage.defaults.object(forKey: "lastActivityTime") as? Date,
                Date().timeIntervalSince(start) < 8 * 3600
            {
                return
            }
            let attributes = PrintAttributes(
                printerName: snapshot.printerName, jobID: id, filename: snapshot.print.filename)
            do {
                let live: Live
                do {
                    live = try Live.request(attributes: attributes, content: content, pushType: .token)
                } catch {
                    live = try Live.request(attributes: attributes, content: content, pushType: nil)
                }
                storage.defaults.set(id, forKey: "lastActivity")
                storage.defaults.set(Date(), forKey: "lastActivityTime")
                watch(live)
            } catch {
                activityStatus = error.localizedDescription
                return
            }
        }
        activityStatus = nil
        lastContent = value
        lastRefresh = .now
    }
}
