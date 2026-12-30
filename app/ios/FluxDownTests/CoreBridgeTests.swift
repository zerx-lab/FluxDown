import CoreBindings
import Foundation
import ShellKit
import Testing

@testable import FluxDown

struct CoreSignalMappingTests {
    /// 通知上的「使用默认项」把这份 JSON 原样交回主机，写法必须与协议的 `SelectionOutcome` 一致。
    @Test(arguments: [
        (.hls(index: 2), ["kind": "hls", "index": 2]),
        (.variant(index: 1), ["kind": "variant", "index": 1]),
        (.bt(indices: [0, 3], saveDir: nil, customName: nil), ["kind": "bt", "indices": [0, 3]]),
        (.fileExists(action: .rename), ["kind": "fileExists", "action": "rename"]),
        (.plugin(identity: "a@b", remember: false), ["kind": "plugin", "identity": "a@b", "remember": false]),
        (.cancelled, ["kind": "cancelled"]),
    ] as [(SelectionOutcomeDto, JSONValue)])
    func defaultAnswerFollowsTheProtocol(choice: SelectionOutcomeDto, expected: JSONValue) {
        let request = SelectionRequestDto(
            requestId: "r", taskId: "t", kind: .hls(options: []), defaultChoice: choice, deadlineUnixMs: 0
        )
        let signal = CoreSignal(.event(event: .selectionPending(request: request)))
        let selection = CoreSelection(requestId: "r", taskId: "t", kind: .other, defaultOutcome: expected)
        #expect(signal == .selectionPending(selection))
    }

    @Test func onlyVodSamplesReachTheShell() {
        func signal(_ fragments: HlsFragmentProgressDto?) -> CoreSignal? {
            let runtime = TaskRuntimeDto(
                taskId: "t", sampleSequence: 1, activeTransfers: 4, connectedPeers: nil, totalBytes: 100, segments: [],
                recording: nil, hlsFragments: fragments, diagnosticLimiterQueueId: nil
            )
            return CoreSignal(.event(event: .taskRuntimeChanged(runtime: runtime)))
        }
        #expect(signal(nil) == nil)
        #expect(signal(.init(written: 5, total: 10)) == .fragments(taskId: "t", HlsFragments(written: 5, total: 10)))
        #expect(signal(.init(written: 5, total: 0)) == .fragments(taskId: "t", nil))
    }

    @Test func revokedDevicesAreNotTargets() {
        let devices = ["kept": false, "revoked": true].map { fingerprint, revoked in
            LinkDeviceDto(
                fingerprint: fingerprint, name: "PC", platform: nil, online: true, defaultSaveDir: nil, pathStyle: nil,
                customName: nil, appVersion: nil, cloudDeviceId: nil, revoked: revoked, grantsControl: false,
                controllable: false, pairedAt: 0, lastSeenAt: 0
            )
        }
        let signal = CoreSignal(.event(event: .linkedDevicesChanged(devices: devices)))
        #expect(signal == .linkDevices([CoreDevice(id: "kept")]))
    }
}

/// 启动真正的本机引擎：核心与 NSH 两个静态库同处一个进程，JSON 经 FFI 往返。不联网，不建任务。
struct LocalHostTests {
    @Test(.timeLimit(.minutes(1)))
    func callsRoundTripThroughTheCore() async throws {
        try await Shell.shared.links.withLink(HostRoster.localId) { link in
            let config = try await link.invoke("daemon.config.get")
            let saveDir = config["values"]?["default_save_dir"]?.stringValue
            #expect(saveDir?.hasPrefix(LocalPaths.documents.path) == true)

            let failure = await #expect(throws: BridgeFailure.self) { try await link.invoke("daemon.no.such") }
            #expect(failure?.code == .invalidArgument || failure?.code == .unsupported)
        }
    }

    @Test(.timeLimit(.minutes(1)))
    func eventStreamStartsWithASnapshot() async throws {
        try await Shell.shared.links.withLink(HostRoster.localId) { link in
            let wire = link.attachWire()
            defer { wire.stop() }
            let batch = try #require(await wire.nextBatch())
            #expect(try JSONValue(json: Data(batch.utf8)).arrayValue?.first?["t"] == "snapshot")
        }
    }
}
