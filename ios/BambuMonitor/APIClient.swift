import Foundation

enum APIError: LocalizedError, Equatable {
    case invalidURL, invalidToken, unauthorized, invalidStream, ended
    case status(Int)

    var errorDescription: String? {
        switch self {
        case .invalidURL: "Use an HTTPS server address. HTTP is available on localhost."
        case .invalidToken: "Enter an API token with 32 to 512 characters and no spaces."
        case .unauthorized: "The server rejected the API token."
        case .invalidStream: "The server sent invalid stream data."
        case .ended: "The connection closed."
        case .status(404): "This record is unavailable."
        case .status(429): "Wait one minute before you try again."
        case .status(503): "This service is unavailable. Check the server settings."
        case .status(let code): "The server returned HTTP \(code)."
        }
    }

    static func check(_ response: URLResponse) throws {
        guard let response = response as? HTTPURLResponse else { throw APIError.invalidStream }
        switch response.statusCode {
        case 200...299: return
        case 401, 403: throw APIError.unauthorized
        default: throw APIError.status(response.statusCode)
        }
    }
}

// Never forward the bearer token to a redirect destination.
private class NoRedirects: NSObject, URLSessionTaskDelegate, @unchecked Sendable {
    func urlSession(
        _ session: URLSession, task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest
    ) async -> URLRequest? { nil }
}

struct APIClient: Sendable {
    let base: URL
    private let token: String

    private static let session: URLSession = {
        let config = URLSessionConfiguration.ephemeral
        config.urlCache = nil
        config.httpShouldSetCookies = false
        config.timeoutIntervalForResource = 24 * 3600
        return URLSession(configuration: config, delegate: NoRedirects(), delegateQueue: nil)
    }()

    init(address: String, token: String) throws {
        let text = address.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let url = URL(string: text), let host = url.host?.lowercased(), !host.isEmpty,
            url.user == nil, url.password == nil, url.query == nil, url.fragment == nil,
            let scheme = url.scheme?.lowercased(),
            scheme == "https" || (scheme == "http" && ["127.0.0.1", "localhost", "[::1]"].contains(host))
        else { throw APIError.invalidURL }
        let token = token.trimmingCharacters(in: .whitespacesAndNewlines)
        guard (32...512).contains(token.utf8.count), token.utf8.allSatisfy({ (33...126).contains($0) })
        else { throw APIError.invalidToken }
        self.base = url
        self.token = token
    }

    private func request(
        _ path: String, method: String = "GET", body: Data? = nil,
        query: [URLQueryItem] = [], timeout: TimeInterval = 12
    ) -> URLRequest {
        var url = base.appending(path: "api/v1").appending(path: path)
        if !query.isEmpty { url.append(queryItems: query) }
        var request = URLRequest(
            url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: timeout)
        request.httpMethod = method
        request.setValue("Bearer " + token, forHTTPHeaderField: "Authorization")
        if let body {
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = body
        }
        return request
    }

    private func send(_ request: URLRequest) async throws -> Data {
        let (data, response) = try await Self.session.data(for: request)
        try APIError.check(response)
        return data
    }

    func status() async throws -> PrinterState {
        try await APIJSON.decoder().decode(PrinterState.self, from: send(request("status")))
    }

    func history(before: Int64? = nil) async throws -> HistoryPage {
        let query = before.map { [URLQueryItem(name: "before", value: String($0))] } ?? []
        return try await APIJSON.decoder().decode(
            HistoryPage.self, from: send(request("history", query: query)))
    }

    func job(_ id: Int64) async throws -> JobDetail {
        try await APIJSON.decoder().decode(JobDetail.self, from: send(request("history/\(id)")))
    }

    func events(receive: @MainActor @Sendable (PrinterState) -> Void) async throws {
        var request = request("events", timeout: 40)
        request.setValue("text/event-stream", forHTTPHeaderField: "Accept")
        let (stream, response) = try await Self.session.bytes(for: request)
        defer { stream.task.cancel() }
        try APIError.check(response)
        guard response.mimeType == "text/event-stream" else { throw APIError.invalidStream }
        var parser = StateEventParser()
        let decoder = APIJSON.decoder()
        for try await byte in stream {
            if let data = try parser.accept(byte) {
                try Task.checkCancellation()
                let status = try decoder.decode(PrinterState.self, from: data)
                await receive(status)
            }
        }
        throw APIError.ended
    }

    func camera(receive: @MainActor @Sendable (Data) -> Void) async throws {
        let (stream, output) = AsyncThrowingStream<Data, Error>.makeStream(
            bufferingPolicy: .bufferingNewest(1))
        let config = URLSessionConfiguration.ephemeral
        config.httpShouldSetCookies = false
        config.urlCache = nil
        let session = URLSession(configuration: config, delegate: CameraReceiver(output), delegateQueue: nil)
        let task = session.dataTask(with: request("camera/stream", timeout: 25))
        defer { session.invalidateAndCancel() }
        task.resume()
        for try await frame in stream {
            try Task.checkCancellation()
            await receive(frame)
        }
        throw APIError.ended
    }

    func register(
        id: String, deviceToken: String, environment: String, preferences: Preferences,
        startToken: String?
    ) async throws -> Bool {
        struct Registration: Encodable {
            let deviceId, token, environment: String
            let preferences: [String: Bool]
            let pushToStartToken: String?
        }
        struct Result: Decodable { let enabled: Bool }
        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        let body = try encoder.encode(
            Registration(
                deviceId: id, token: deviceToken, environment: environment,
                preferences: preferences.remote, pushToStartToken: startToken))
        let data = try await send(request("devices", method: "POST", body: body))
        return try JSONDecoder().decode(Result.self, from: data).enabled
    }

    func unregister(device: String) async throws {
        _ = try await send(request("devices/\(device)", method: "DELETE"))
    }

    func testPush(device: String) async throws {
        _ = try await send(request("devices/\(device)/test", method: "POST"))
    }

    func register(activity: String, token: String, job: Int64, device: String) async throws {
        let body = try JSONSerialization.data(withJSONObject: ["job_id": job, "token": token])
        _ = try await send(request("devices/\(device)/activities/\(activity)", method: "PUT", body: body))
    }

    func unregister(activity: String, device: String) async throws {
        _ = try await send(request("devices/\(device)/activities/\(activity)", method: "DELETE"))
    }
}

/// URLSession uses a serial delegate queue. Only its callbacks mutate this parser.
private final class CameraReceiver: NoRedirects, URLSessionDataDelegate, @unchecked Sendable {
    private let output: AsyncThrowingStream<Data, Error>.Continuation
    private var parser = MJPEGParser()

    init(_ output: AsyncThrowingStream<Data, Error>.Continuation) { self.output = output }

    func urlSession(
        _ session: URLSession, dataTask: URLSessionDataTask,
        didReceive response: URLResponse
    ) async -> URLSession.ResponseDisposition {
        do {
            try APIError.check(response)
            switch response.mimeType {
            case "multipart/x-mixed-replace": break
            case "image/jpeg": try parser.beginPart(length: response.expectedContentLength)
            default: throw APIError.invalidStream
            }
            return .allow
        } catch {
            output.finish(throwing: error)
            return .cancel
        }
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
        do {
            try parser.accept(data) { output.yield($0) }
        } catch {
            output.finish(throwing: error)
            dataTask.cancel()
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        output.finish(throwing: error ?? APIError.ended)
    }
}
