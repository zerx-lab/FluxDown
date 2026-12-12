import FluxDomain
import Foundation
import Testing

/// 账户 DTO 解码（真实 serde 形状）+ 昵称 / Origin ID / 密码 / 错误映射等纯规则。
struct AccountProtocolTests {
    private static func decode<T: Decodable>(_ json: String, as type: T.Type = T.self) throws -> T {
        try ProtocolJSON.decode(T.self, from: Data(json.utf8), what: "test")
    }

    // MARK: 会话

    private static let sessionJSON = """
    {"user":{"id":"u1","email":"zero@example.com","nickname":"Zero","plan":"pro","status":"active",
      "createdAt":"2025-01-02T03:04:05Z","lastLoginAt":null,"originId":12345,"originIdChanged":false,
      "membershipOrdinal":7,"hasPassword":true,"futureField":1},
     "entitlements":{"originIdEdit":true,"maxDevices":5,"tags":["a"]},
     "currentPlan":{"code":"pro","name":"Pro","description":"x","badge":"PRO","icon":"crown","color":"#fff",
       "badgeStyle":"medal","badgeColor":"FFAA00","badgeNumbered":true,"badgeNumberDigits":4,"priceMinor":100,
       "currency":"CNY","highlights":[],"entitlements":{},"sort":1,"campaign":null,"purchasable":true},
     "device":{"id":"row1","deviceId":"dev-1","name":"iPhone","platform":"ios","createdAt":"2025-01-02T03:04:05Z",
       "lastSeenAt":"2025-02-02T03:04:05Z","lastIp":null,"appVersion":"1.0.0","isOnline":true,"isCurrent":true,
       "defaultSaveDir":"/var/mobile/Documents","pathStyle":"posix"}}
    """

    @Test func sessionDecodesWithPlanEntitlementsAndDeviceAndIgnoresUnknownKeys() throws {
        let session = try Self.decode(Self.sessionJSON, as: AgentSessionDto.self)
        #expect(session.user.id == "u1")
        #expect(session.user.originId == 12345)
        #expect(session.user.hasPassword == true)
        #expect(session.user.status == .active)
        #expect(session.entitlements["originIdEdit"] == .bool(true))
        #expect(session.entitlements["maxDevices"]?.intValue == 5)
        #expect(session.currentPlan?.badgeStyle == "medal")
        #expect(session.device.id == "row1")
        #expect(session.device.deviceId == "dev-1")
        #expect(session.device.pathStyle == .posix)
        #expect(AccountRules.canEditOriginId(session))
        #expect(AccountRules.planBadgeText(session.currentPlan!, ordinal: session.user.membershipOrdinal) == "PRO No.0007")
    }

    @Test func loggedOutSectionIsNullAndMissingOptionalsDefault() throws {
        let none = try Self.decode("null", as: AgentSessionDto?.self)
        #expect(none == nil)
        let user = try Self.decode(#"{"id":"u","email":"a@b.co"}"#, as: CloudUser.self)
        #expect(user.nickname == "")
        #expect(user.status == .active)
        #expect(user.originIdChanged == false)
        #expect(user.hasPassword == nil)
        let unknown = try Self.decode(#"{"id":"u","email":"a@b.co","status":"frozen"}"#, as: CloudUser.self)
        #expect(unknown.status == .unknown("frozen"))
    }

    @Test func loginResultDecodesEveryStatusLeniently() throws {
        let ok = try Self.decode(#"{"status":"ok","session":\#(Self.sessionJSON)}"#, as: AgentLoginResult.self)
        guard case let .ok(session) = ok else {
            Issue.record("expected ok")
            return
        }
        #expect(session.user.email == "zero@example.com")

        let verify = try Self.decode(#"{"status":"deviceVerificationRequired","ttlSeconds":300,"willReplaceDevices":true}"#, as: AgentLoginResult.self)
        #expect(verify == .deviceVerificationRequired(ttlSeconds: 300, willReplaceDevices: true))
        let bare = try Self.decode(#"{"status":"deviceVerificationRequired","ttlSeconds":60}"#, as: AgentLoginResult.self)
        #expect(bare == .deviceVerificationRequired(ttlSeconds: 60, willReplaceDevices: false))
        let other = try Self.decode(#"{"status":"mfaRequired"}"#, as: AgentLoginResult.self)
        #expect(other == .unknown(status: "mfaRequired"))
    }

    @Test func cloudConnectionAndParamsMatchWireShape() throws {
        let connection = try Self.decode(#"{"state":"reconnecting","lastError":"boom","lastErrorReason":"cloudUnreachable"}"#, as: CloudConnectionDto.self)
        #expect(connection.state == .reconnecting)
        #expect(connection.lastErrorReason == "cloudUnreachable")
        #expect(try Self.decode(#"{"state":"warping"}"#, as: CloudConnectionDto.self).state == .unknown("warping"))

        // 可选字段省略；键名 camelCase。
        let register = try ProtocolJSON.encode(RegisterParams(email: "a@b.co", password: "pw"), what: "t")
        #expect(String(decoding: register, as: UTF8.self) == #"{"email":"a@b.co","password":"pw"}"#)
        let change = try ProtocolJSON.encode(ChangeEmailParams(email: "n@b.co", oldCode: "1", newCode: "2"), what: "t")
        #expect(String(decoding: change, as: UTF8.self) == #"{"email":"n@b.co","newCode":"2","oldCode":"1"}"#)
        let password = try ProtocolJSON.encode(ChangePasswordParams(newPassword: "n", code: "9"), what: "t")
        #expect(String(decoding: password, as: UTF8.self) == #"{"code":"9","newPassword":"n"}"#)
        #expect(try Self.decode(#"{"ttlSeconds":300}"#, as: TtlResult.self).ttlSeconds == 300)
        #expect(try Self.decode(#"{"available":false,"reason":"invalid"}"#, as: OriginIdCheckResult.self).reason == "invalid")
    }

    // MARK: 昵称 / Origin ID / 邮箱 / 密码

    @Test func nicknameIsTrimmedAndCountedInUnicodeScalars() {
        #expect(AccountRules.isValidNickname("Zero"))
        #expect(AccountRules.isValidNickname("  Zero \n"))
        #expect(!AccountRules.isValidNickname(""))
        #expect(!AccountRules.isValidNickname("   \t\u{3000}"))
        #expect(AccountRules.isValidNickname(String(repeating: "a", count: 32)))
        #expect(!AccountRules.isValidNickname(String(repeating: "a", count: 33)))
        // 32 个码点（含 emoji）仍合法；33 个不合法；空白只在两端裁剪。
        #expect(AccountRules.isValidNickname(String(repeating: "😀", count: 32)))
        #expect(!AccountRules.isValidNickname(String(repeating: "😀", count: 33)))
        #expect(AccountRules.isValidNickname("a b"))
        #expect(AccountRules.trimmed(" \u{00A0}x\u{2003}") == "x")
    }

    @Test func deviceNameRuleIs1To64() {
        #expect(AccountRules.isValidDeviceName("iPhone"))
        #expect(!AccountRules.isValidDeviceName("  "))
        #expect(AccountRules.isValidDeviceName(String(repeating: "x", count: 64)))
        #expect(!AccountRules.isValidDeviceName(String(repeating: "x", count: 65)))
    }

    @Test func displayNameFallsBackToEmailLocalPart() {
        #expect(AccountRules.displayName(CloudUser(id: "1", email: "zero@example.com", nickname: " Zero ")) == "Zero")
        #expect(AccountRules.displayName(CloudUser(id: "1", email: "zero@example.com", nickname: "  ")) == "zero")
        #expect(AccountRules.avatarInitial(CloudUser(id: "1", email: "zero@example.com")) == "Z")
    }

    @Test func originIdParsingAndEditGate() throws {
        #expect(AccountRules.parseOriginId("10000") == 10000)
        #expect(AccountRules.parseOriginId(" 123456 ") == 123_456)
        #expect(AccountRules.parseOriginId("9999") == nil)
        #expect(AccountRules.parseOriginId("12a4") == nil)
        #expect(AccountRules.parseOriginId("-10001") == nil)
        #expect(AccountRules.parseOriginId("") == nil)
        #expect(AccountRules.parseOriginId("9007199254740992") == nil)

        var session = try Self.decode(Self.sessionJSON, as: AgentSessionDto.self)
        #expect(AccountRules.canEditOriginId(session))
        session.user.originIdChanged = true
        #expect(!AccountRules.canEditOriginId(session))
        session.user.originIdChanged = false
        session.entitlements["originIdEdit"] = .bool(false)
        #expect(!AccountRules.canEditOriginId(session))
        session.entitlements.removeValue(forKey: "originIdEdit")
        #expect(!AccountRules.canEditOriginId(session))
    }

    @Test func emailPatternMatchesWebRegex() {
        for good in ["a@b.co", "zero+x@example.com", "a@b.c.d", "a@.b.c", "a@b.."] { #expect(AccountRules.isValidEmail(good), "\(good)") }
        for bad in ["", "a", "a@b", "@b.co", "a@", "a@b.", "a b@c.de", "a@@b.co", "a@b .co", "a@bc", "a@.b"] { #expect(!AccountRules.isValidEmail(bad), "\(bad)") }
    }

    @Test func passwordRulesCheckLengthMismatchAndSameAsCurrentInOrder() {
        #expect(AccountRules.newPasswordErrorKey(new: "short", confirm: "short", current: nil) == "accountErrorPasswordTooShort")
        // 8 个码点（emoji 各算 1）满足长度。
        #expect(AccountRules.newPasswordErrorKey(new: String(repeating: "😀", count: 8), confirm: String(repeating: "😀", count: 8), current: nil) == nil)
        #expect(AccountRules.newPasswordErrorKey(new: "longenough", confirm: "different1", current: nil) == "accountPasswordMismatch")
        #expect(AccountRules.newPasswordErrorKey(new: "longenough", confirm: "longenough", current: "longenough") == "accountPasswordSameAsCurrent")
        #expect(AccountRules.newPasswordErrorKey(new: "longenough", confirm: "longenough", current: "other-pass") == nil)
    }

    // MARK: 头像

    @Test func avatarUrlDecodesAndDefaultsToNil() throws {
        let withAvatar = try Self.decode(
            #"{"id":"u","email":"a@b.co","avatarUrl":"https://cloud.fluxdown.com/api/v1/avatars/u/0123456789abcdef.png"}"#,
            as: CloudUser.self
        )
        #expect(withAvatar.avatarUrl == "https://cloud.fluxdown.com/api/v1/avatars/u/0123456789abcdef.png")
        #expect(AccountRules.avatarURL(withAvatar)?.host == "cloud.fluxdown.com")
        let explicitNull = try Self.decode(#"{"id":"u","email":"a@b.co","avatarUrl":null}"#, as: CloudUser.self)
        #expect(explicitNull.avatarUrl == nil)
        let legacy = try Self.decode(#"{"id":"u","email":"a@b.co"}"#, as: CloudUser.self)
        #expect(legacy.avatarUrl == nil)
        #expect(AccountRules.avatarURL(legacy) == nil)
        let session = try Self.decode(Self.sessionJSON, as: AgentSessionDto.self)
        #expect(session.user.avatarUrl == nil)
    }

    @Test func avatarURLOnlyAcceptsHttpWithHost() {
        func url(_ raw: String?) -> URL? { AccountRules.avatarURL(CloudUser(id: "u", email: "a@b.co", avatarUrl: raw)) }
        #expect(url("  http://10.0.0.2:8080/a.png ")?.absoluteString == "http://10.0.0.2:8080/a.png")
        #expect(url("HTTPS://cloud.example/a.jpg") != nil)
        #expect(url("") == nil)
        #expect(url("   ") == nil)
        #expect(url("/api/v1/avatars/u/a.png") == nil)
        #expect(url("file:///etc/passwd") == nil)
        #expect(url("javascript:alert(1)") == nil)
        #expect(url("https://") == nil)
    }

    @Test func avatarSourceLimitIsTenMiB() {
        #expect(AccountRules.avatarSourceMaxBytes == 10_485_760)
        #expect(!AccountRules.isAvatarSourceTooLarge(byteCount: 0))
        #expect(!AccountRules.isAvatarSourceTooLarge(byteCount: 10 * 1024 * 1024))
        #expect(AccountRules.isAvatarSourceTooLarge(byteCount: 10 * 1024 * 1024 + 1))
    }

    @Test func avatarFailuresClassifyByReasonThenCode() {
        #expect(AccountRules.avatarFailure(HostError(.invalidArgument, message: "data")) == .invalid)
        #expect(AccountRules.avatarFailure(HostError(.unavailable, reason: "storageUnavailable", retryable: true)) == .unavailable)
        #expect(AccountRules.avatarFailure(HostError(.internal, reason: "storageUnavailable")) == .unavailable)
        #expect(AccountRules.avatarFailure(HostError(.unavailable, reason: "rateLimited", retryable: true)) == .failed)
        #expect(AccountRules.avatarFailure(HostError(.timeout)) == .failed)
        #expect(AccountRules.avatarFailure(HostError(.unauthorized, reason: "sessionExpired")) == .failed)
    }

    @Test func avatarMethodsAndParamsMatchTheWire() throws {
        #expect(HostMethod.agentProfileSetAvatar == "agent.profile.setAvatar")
        #expect(HostMethod.agentProfileClearAvatar == "agent.profile.clearAvatar")
        let encoded = try JSONEncoder().encode(ProfileAvatarSetParams(data: Data([1, 2, 3]).base64EncodedString()))
        #expect(String(decoding: encoded, as: UTF8.self) == #"{"data":"AQID"}"#)
    }

    // MARK: 验证码倒计时

    @Test func sentCodeRestoresRemainingAndCooldown() {
        let record = AccountRules.SentCode(sentAtMs: 1_000_000, ttlSeconds: 300)
        let early = AccountRules.restore(record, nowMs: 1_000_000 + 10_000)
        #expect(early == AccountRules.RestoredCode(ttlSeconds: 300, remaining: 290, cooldown: 50))
        let mid = AccountRules.restore(record, nowMs: 1_000_000 + 100_500)
        #expect(mid == AccountRules.RestoredCode(ttlSeconds: 300, remaining: 200, cooldown: 0))
        #expect(AccountRules.restore(record, nowMs: 1_000_000 + 400_000) == nil)
        // 时钟回拨按未过去处理。
        #expect(AccountRules.restore(record, nowMs: 900_000)?.remaining == 300)
        // 有效期短于冷却：冷却不超过有效期。
        let short = AccountRules.SentCode(sentAtMs: 0, ttlSeconds: 30)
        #expect(AccountRules.restore(short, nowMs: 5_000) == AccountRules.RestoredCode(ttlSeconds: 30, remaining: 25, cooldown: 25))
        #expect(AccountRules.resendCooldown(remaining: 290, ttlSeconds: 300) == 50)
        #expect(AccountRules.resendCooldown(remaining: 200, ttlSeconds: 300) == 0)
    }

    // MARK: 错误映射

    @Test func reasonWinsOverCodeAndContextRefinesTheFallback() {
        let rate = HostError(.unavailable, reason: "rateLimited", retryable: true)
        #expect(AccountRules.errorKey(rate, context: .login) == "accountErrorRateLimited")
        #expect(AccountRules.errorKey(HostError(.unauthorized), context: .login) == "accountErrorInvalidCredentials")
        #expect(AccountRules.errorKey(HostError(.unauthorized), context: .general) == "localServiceActionFailed")
        #expect(AccountRules.errorKey(HostError(.invalidArgument), context: .code) == "accountErrorInvalidCode")
        #expect(AccountRules.errorKey(HostError(.invalidArgument), context: .register) == "accountErrorValidation")
        #expect(AccountRules.errorKey(HostError(.conflict), context: .register) == "accountErrorEmailTaken")
        #expect(AccountRules.errorKey(HostError(.unsupported), context: .register) == "accountErrorRegistrationClosed")
        #expect(AccountRules.errorKey(HostError(.unavailable, retryable: true), context: .login) == "accountErrorNetwork")
        #expect(AccountRules.errorKey(HostError(.unavailable, retryable: true), context: .sync) == "cloudSyncErrorNetwork")
        // 不带 reason 的 unavailable：本机服务问题，不显示「无法连接对端地址」。
        #expect(AccountRules.errorKey(HostError(.unavailable, retryable: true), context: .pairing) == "localServiceDisconnected")
        #expect(AccountRules.errorKey(HostError(.unavailable, reason: "pairingPeerUnreachable"), context: .pairing) == "errReasonPairingPeerUnreachable")
        #expect(AccountRules.errorKey(HostError(.timeout, reason: "pairingTimeout"), context: .pairing) == "errReasonPairingTimeout")
        #expect(AccountRules.errorKey(HostError(.unauthorized, reason: "peerClockSkew"), context: .pairing) == "errReasonPeerClockSkew")
        #expect(AccountRules.errorKey(HostError(.invalidArgument), context: .pairing) == "localPairingAddressInvalid")
        // 云端已没有该远程任务：按 reason 显示专用文案（新 host）；旧 host 只有 notFound，仍落通用文案。
        #expect(AccountRules.errorKey(HostError(.notFound, reason: "remoteTaskGone")) == "errReasonRemoteTaskGone")
        #expect(AccountRules.errorKey(forReason: "remoteTaskGone") == "errReasonRemoteTaskGone")
        #expect(AccountRules.errorKey(HostError(.timeout)) == "localServiceDisconnected")
        #expect(AccountRules.errorKey(HostError(.conflict)) == "localServiceConflict")
        #expect(AccountRules.errorKey(HostError(.conflict, reason: "taskFileClearPending")) == "errReasonTaskFileClearPending")
        #expect(AccountRules.errorKey(HostError(.conflict, reason: "changeUrlCredentialOrigin")) == "errReasonChangeUrlCredentialOrigin")
        #expect(AccountRules.errorKey(HostError(.conflict, reason: "changeUrlCheckpoint")) == "errReasonChangeUrlCheckpoint")
        #expect(AccountRules.errorKey(HostError(.notFound)) == "localServiceInvalidArgument")
        // 同一 reason 在同步场景换文案；未映射的 reason 回退按码。
        let untrusted = HostError(.unauthorized, reason: "deviceUntrusted")
        #expect(AccountRules.errorKey(untrusted, context: .login) == "accountErrorDeviceUntrusted")
        #expect(AccountRules.errorKey(untrusted, context: .sync) == "cloudSyncErrorDeviceUntrusted")
        #expect(AccountRules.errorKey(HostError(.internal, reason: "marketUnreachable")) == "localServiceActionFailed")
    }

    @Test func registrationIncompleteIsDetectedFromReasonOrLegacyConflict() {
        #expect(AccountRules.isRegistrationIncomplete(HostError(.conflict, reason: "registrationIncomplete")))
        #expect(AccountRules.isRegistrationIncomplete(HostError(.conflict)))
        #expect(!AccountRules.isRegistrationIncomplete(HostError(.conflict, reason: "emailTaken")))
        #expect(!AccountRules.isRegistrationIncomplete(HostError(.unauthorized)))
    }

    @Test func sessionRevokedReasonsMapToOneOffMessages() {
        #expect(AccountRules.sessionRevokedKey(reason: "deviceUntrusted") == "accountSessionRevokedUntrusted")
        #expect(AccountRules.sessionRevokedKey(reason: "passwordChanged") == "accountSessionRevokedPasswordChanged")
        #expect(AccountRules.sessionRevokedKey(reason: "accountDisabled") == "accountErrorAccountDisabled")
        #expect(AccountRules.sessionRevokedKey(reason: "sessionExpired") == "accountSessionRevokedExpired")
        #expect(AccountRules.sessionRevokedKey(reason: "whatever") == "accountSessionRevokedExpired")
    }

    // MARK: 套餐徽标

    @Test func badgeTextAndColor() throws {
        var plan = CloudPlan(code: "p", badge: "  VIP ")
        #expect(AccountRules.planBadgeText(plan, ordinal: 12) == "VIP")
        plan.badgeNumbered = true
        plan.badgeNumberDigits = 3
        #expect(AccountRules.planBadgeText(plan, ordinal: 12) == "VIP No.012")
        #expect(AccountRules.planBadgeText(plan, ordinal: 123_456) == "VIP No.123456")
        #expect(AccountRules.planBadgeText(plan, ordinal: nil) == "VIP")
        plan.badgeNumberDigits = 99
        #expect(AccountRules.planBadgeText(plan, ordinal: 5) == "VIP No.000005")
        plan.badge = "  "
        #expect(AccountRules.planBadgeText(plan, ordinal: 5) == nil)
        plan.badge = nil
        #expect(AccountRules.planBadgeText(plan, ordinal: 5) == nil)

        let rgb = try #require(AccountRules.parseBadgeColor("#FF8000"))
        #expect(rgb.alpha == 1 && rgb.red == 1 && abs(rgb.green - 128.0 / 255) < 1e-9 && rgb.blue == 0)
        let argb = try #require(AccountRules.parseBadgeColor("80FF0000"))
        #expect(abs(argb.alpha - 128.0 / 255) < 1e-9 && argb.red == 1)
        #expect(AccountRules.parseBadgeColor("") == nil)
        #expect(AccountRules.parseBadgeColor("12345") == nil)
        #expect(AccountRules.parseBadgeColor("GGGGGG") == nil)
    }

    @Test func connectionPresence() {
        let connected = CloudConnectionDto(state: .connected)
        #expect(CloudPresence.isKnown(connected, localReady: true))
        #expect(!CloudPresence.isKnown(connected, localReady: false))
        #expect(!CloudPresence.isKnown(CloudConnectionDto(state: .reconnecting), localReady: true))
        #expect(!CloudPresence.isKnown(nil, localReady: true))
        #expect(CloudPresence.labelKey(nil, localReady: true) == "cloudConnectionDisconnected")
        #expect(CloudPresence.labelKey(connected, localReady: false) == "localServiceDisconnected")
        #expect(CloudPresence.deviceKey(isOnline: true, presenceKnown: false) == "devicePresenceUnknown")
        #expect(CloudPresence.deviceKey(isOnline: false, presenceKnown: true) == "deviceOffline")
    }
}

/// 头像裁剪几何（纯函数）：cover 初始居中、拖动夹取、缩放锚点与夹回、crop 换算（非方形横竖两种）、视口改变。
struct AvatarCropGeometryTests {
    private static func approx(_ a: Double, _ b: Double) -> Bool { abs(a - b) < 1e-9 }

    private static func geometry(width: Double, height: Double, viewport: Double = 100) throws -> AvatarCropGeometry {
        try #require(AvatarCropGeometry(viewport: viewport, imageWidth: width, imageHeight: height))
    }

    @Test func rejectsNonPositiveOrNonFiniteDimensions() {
        #expect(AvatarCropGeometry(viewport: 0, imageWidth: 10, imageHeight: 10) == nil)
        #expect(AvatarCropGeometry(viewport: 100, imageWidth: 0, imageHeight: 10) == nil)
        #expect(AvatarCropGeometry(viewport: 100, imageWidth: 10, imageHeight: -1) == nil)
        #expect(AvatarCropGeometry(viewport: .nan, imageWidth: 10, imageHeight: 10) == nil)
        #expect(AvatarCropGeometry(viewport: 100, imageWidth: .infinity, imageHeight: 10) == nil)
    }

    @Test func initialStateCoversViewportCentered() throws {
        let square = try Self.geometry(width: 300, height: 300)
        #expect(square.zoom == 1)
        #expect(square.crop == AvatarCrop(x: 0, y: 0, size: 1))

        let landscape = try Self.geometry(width: 400, height: 200)
        #expect(Self.approx(landscape.displayedHeight, 100))
        #expect(Self.approx(landscape.offsetX, -50))
        #expect(landscape.offsetY == 0)
        #expect(landscape.crop == AvatarCrop(x: 0.25, y: 0, size: 1))

        let portrait = try Self.geometry(width: 200, height: 400)
        #expect(Self.approx(portrait.offsetY, -50))
        #expect(portrait.crop == AvatarCrop(x: 0, y: 0.25, size: 1))
    }

    @Test func dragIsClampedToImageEdges() throws {
        var g = try Self.geometry(width: 400, height: 200)
        g.setOffset(x: 500, y: 500)
        #expect(g.offsetX == 0 && g.offsetY == 0)
        #expect(g.crop == AvatarCrop(x: 0, y: 0, size: 1))
        g.setOffset(x: -500, y: -500)
        #expect(Self.approx(g.offsetX, -100) && g.offsetY == 0)
        #expect(g.crop == AvatarCrop(x: 0.5, y: 0, size: 1))
        g.setOffset(x: .nan, y: 3)
        #expect(Self.approx(g.offsetX, -100))
    }

    @Test func fourTimesZoomHalvesTwiceAndKeepsCenter() throws {
        var g = try Self.geometry(width: 400, height: 200)
        g.setZoom(4)
        #expect(g.crop.size == 0.25)
        // 视口中心对应的图片点（中心）不动：框 50px 方形，左上 (175, 75)。
        #expect(Self.approx(g.crop.x, 175.0 / 400))
        #expect(Self.approx(g.crop.y, 75.0 / 200))

        var tall = try Self.geometry(width: 200, height: 400)
        tall.setZoom(4)
        #expect(tall.crop.size == 0.25)
        #expect(Self.approx(tall.crop.x, 75.0 / 200))
        #expect(Self.approx(tall.crop.y, 175.0 / 400))
    }

    @Test func zoomIsClampedAndInvalidIgnored() throws {
        var g = try Self.geometry(width: 300, height: 300)
        g.setZoom(9)
        #expect(g.zoom == 4)
        g.setZoom(.nan)
        #expect(g.zoom == 4)
        g.setZoom(0.2)
        #expect(g.zoom == 1)
        #expect(g.crop == AvatarCrop(x: 0, y: 0, size: 1))
    }

    @Test func zoomingOutPullsOffsetsBackToCoverViewport() throws {
        var g = try Self.geometry(width: 400, height: 200)
        g.setZoom(4)
        g.setOffset(x: -10_000, y: -10_000)
        #expect(Self.approx(g.crop.x, 0.875) && Self.approx(g.crop.y, 0.75))
        g.setZoom(1)
        #expect(g.offsetX <= 0 && g.offsetY <= 0)
        #expect(g.offsetX + g.displayedWidth >= g.viewport - 1e-9)
        #expect(g.offsetY + g.displayedHeight >= g.viewport - 1e-9)
        #expect(Self.approx(g.crop.x, 0.5) && g.crop.y == 0 && g.crop.size == 1)
    }

    @Test func cropStaysInsideWireRangeAtEveryCorner() throws {
        for (w, h) in [(400.0, 200.0), (200.0, 400.0), (300.0, 300.0)] {
            for zoom in [1.0, 1.7, 4.0] {
                for (ox, oy) in [(1e6, 1e6), (-1e6, -1e6), (1e6, -1e6), (-1e6, 1e6)] {
                    var g = try Self.geometry(width: w, height: h)
                    g.setZoom(zoom)
                    g.setOffset(x: ox, y: oy)
                    let c = g.crop
                    #expect(c.x >= 0 && c.x < 1 && c.y >= 0 && c.y < 1)
                    #expect(c.size > 0 && c.size <= 1)
                    #expect(c.x + c.size * g.shortSide / w <= 1 + 1e-9)
                    #expect(c.y + c.size * g.shortSide / h <= 1 + 1e-9)
                }
            }
        }
    }

    @Test func resizeKeepsTheCropRegion() throws {
        var g = try Self.geometry(width: 300, height: 300)
        g.setZoom(2)
        g.setOffset(x: -30, y: -60)
        let before = g.crop
        #expect(Self.approx(before.x, 0.15) && Self.approx(before.y, 0.3) && before.size == 0.5)
        g.resize(viewport: 200)
        #expect(g.viewport == 200)
        #expect(Self.approx(g.crop.x, before.x) && Self.approx(g.crop.y, before.y) && g.crop.size == before.size)
        g.resize(viewport: 0)
        #expect(g.viewport == 200)
    }

    @Test func setAvatarParamsOmitCropKeyWhenNilAndEncodeItOtherwise() throws {
        let plain = try JSONEncoder().encode(ProfileAvatarSetParams(data: "AQID"))
        #expect(String(decoding: plain, as: UTF8.self) == #"{"data":"AQID"}"#)

        let crop = AvatarCrop(x: 0.25, y: 0, size: 0.5)
        let encoded = try JSONEncoder().encode(ProfileAvatarSetParams(data: "AQID", crop: crop))
        let object = try #require(JSONSerialization.jsonObject(with: encoded) as? [String: Any])
        #expect(object["data"] as? String == "AQID")
        let wire = try #require(object["crop"] as? [String: Double])
        #expect(wire == ["x": 0.25, "y": 0, "size": 0.5])
        #expect(try JSONDecoder().decode(ProfileAvatarSetParams.self, from: encoded).crop == crop)
    }
}
