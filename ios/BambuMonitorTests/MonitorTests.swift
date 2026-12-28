import Foundation
import XCTest

@testable import BambuMonitor

final class MonitorTests: XCTestCase {
    private func sample() throws -> PrinterState {
        let data = Data(
            """
            {"printer_id":"fixture","printer_name":"Workshop","connection_state":"connected",
            "last_update_at":"2026-08-13T04:05:06.987654321Z","revision":234,
            "print":{"state":"printing","job_id":81,"filename":"Planter","progress_percent":50,
              "estimated_completion_at":"2026-08-13T05:05:06Z","remaining_seconds":3600,"current_layer":145,
              "total_layers":300,"unknown":false},
            "temperatures":{"nozzle_actual":220.2,"bed_target":60},
            "hardware":{"unknown":true},"alerts":{"active_errors":[],"warnings":[],"filament_required":false},
            "camera":{"enabled":true,"available":true}}
            """.utf8)
        return try APIJSON.decoder().decode(PrinterState.self, from: data)
    }

    func testStatusAndActivityContent() throws {
        var state = try sample()
        XCTAssertEqual(state.print.jobId, 81)
        XCTAssertEqual(state.print.layerText, "145 / 300")
        XCTAssertEqual(state.temperatures.nozzleActual, 220.2)
        XCTAssertNil(state.temperatures.bedActual)
        let activity = state.activityContent
        XCTAssertEqual(activity.progress, 50)
        XCTAssertEqual(activity.finish, state.print.estimatedCompletionAt)
        XCTAssertFalse(activity.needsAttention)
        state.alerts.filamentRequired = true
        XCTAssertTrue(state.activityContent.needsAttention)
        let payload = Data(
            """
            {"state":"paused","progress":50,"eta":null,"remainingSeconds":3600,
            "connected":true,"needsAttention":true}
            """.utf8)
        let paused = try JSONDecoder().decode(PrintAttributes.ContentState.self, from: payload)
        XCTAssertEqual(paused.state, .paused)
        XCTAssertNil(paused.finish)
        let attributes = Data(#"{"jobID":81,"printerName":"Workshop","filename":"Planter"}"#.utf8)
        XCTAssertEqual(try JSONDecoder().decode(PrintAttributes.self, from: attributes).jobID, 81)
    }

    func testCacheIsScopedToServerAndImmediatelyMarkedStaleOnLaunch() throws {
        let suite = UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let storage = LocalStorage(defaults: defaults)
        let state = try sample()
        storage.cache(state, for: "https://a")
        XCTAssertNil(storage.cached(for: "https://b"))
        XCTAssertEqual(storage.cached(for: "https://a"), state)
        XCTAssertFalse(Link.connecting.display(state).fresh)
        let current = try XCTUnwrap(state.lastUpdateAt)
        XCTAssertTrue(Link.online.display(state, at: current).fresh)
        XCTAssertFalse(Link.online.display(state, at: current.addingTimeInterval(121)).fresh)
        XCTAssertNotEqual(Link.unauthorized.display(state).text, Link.offline.display(state).text)
        storage.reset()
        XCTAssertNil(storage.cached(for: "https://a"))
    }

    func testStatusAndHistoryUseUTC() throws {
        let page = Data(
            """
            {"jobs":[{"id":10,"first_seen_at":"2026-08-13T01:00:00Z",
            "ended_at":"2026-08-13T02:00:00.000+00:00","outcome":"failed","errors":["Test"]}],
            "next_before":10}
            """.utf8)
        let history = try APIJSON.decoder().decode(HistoryPage.self, from: page)
        let job = try XCTUnwrap(history.jobs.first)
        XCTAssertEqual(try XCTUnwrap(job.endedAt).timeIntervalSince(job.firstSeenAt), 3600)
        XCTAssertEqual(job.outcome, .failed)
        XCTAssertEqual(history.nextBefore, 10)
        XCTAssertNil(job.durationSeconds)
    }

    func testIncrementalSSEWithCommentsAndMultipleEvents() throws {
        var parser = StateEventParser()
        let raw =
            ": keepalive\r\n\r\nevent: other\ndata: skip\n\nevent: printer_state\r\nid: 72\r\ndata: {\"job\":\r\ndata: 3}\r\n\r\nevent:printer_state\ndata: {}\n\n"
        let events = try raw.utf8.compactMap { try parser.accept($0) }
        XCTAssertEqual(events.map { String(decoding: $0, as: UTF8.self) }, ["{\"job\":\n3}", "{}"])
        for _ in 0..<262144 { _ = try parser.accept(65) }
        XCTAssertThrowsError(try parser.accept(65))
    }

    func testMJPEGFramingAcrossEveryByteBoundary() throws {
        let frame = Data([255, 216, 255, 31, 13, 10, 255, 217])
        let part =
            Data("--frame\r\nContent-Type: image/jpeg\r\nContent-Length: 8\r\n\r\n".utf8) + frame
            + Data("\r\n".utf8)
        let stream = part + part
        for cut in 0...stream.count {
            var parser = MJPEGParser()
            var images: [Data] = []
            try parser.accept(stream.prefix(cut)) { images.append($0) }
            try parser.accept(stream.dropFirst(cut)) { images.append($0) }
            XCTAssertEqual(images, [frame, frame])
        }
        var parser = MJPEGParser()
        XCTAssertThrowsError(
            try parser.accept(Data("--frame\r\nContent-Length: 9000000\r\n\r\n".utf8)) { _ in })
    }

    func testNativeMultipartResponseWithSplitJPEGData() throws {
        var parser = MJPEGParser()
        let jpeg = Data([255, 216, 255, 224]) + Data(repeating: 42, count: 406358) + Data([255, 217])
        var received: [Data] = []
        for _ in 0..<3 {
            try parser.beginPart(length: Int64(jpeg.count))
            try parser.accept(jpeg.prefix(32768)) { received.append($0) }
            try parser.accept(jpeg.dropFirst(32768)) { received.append($0) }
        }
        XCTAssertEqual(received, [jpeg, jpeg, jpeg])
        XCTAssertThrowsError(try parser.beginPart(length: -1))
    }

    func testCredentialsAndAuthentication() throws {
        let token = UUID().uuidString
        for address in [
            "file:///tmp", "http://printer.local", "https://user:pw@monitor", "https://monitor/?x=1",
        ] {
            XCTAssertThrowsError(try APIClient(address: address, token: token))
        }
        let base = try APIClient(address: "http://127.0.0.1:8080", token: token).base
        XCTAssertThrowsError(try APIClient(address: "https://monitor", token: "short"))
        let response = try XCTUnwrap(
            HTTPURLResponse(url: base, statusCode: 401, httpVersion: nil, headerFields: nil))
        XCTAssertThrowsError(try APIError.check(response)) { XCTAssertEqual($0 as? APIError, .unauthorized) }
        XCTAssertFalse(Preferences().remote["completed"] == true)
    }

    func testRoutesAndReconnectDelay() {
        XCTAssertEqual(NotificationRoute(userInfo: ["job_id": NSNumber(value: 37)]), .detail(37))
        XCTAssertEqual(NotificationRoute(userInfo: ["job_id": -1]), .dashboard)
        XCTAssertEqual(NotificationRoute(userInfo: [:]), .dashboard)
        var retry = RetryDelay()
        for _ in 0..<20 { _ = retry.next() }
        XCTAssertEqual(retry.next(), .seconds(30))
        retry.reset()
        XCTAssertEqual(retry.next(), .seconds(1))
    }
}
