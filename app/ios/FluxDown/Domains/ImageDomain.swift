import Foundation
import PhotosUI
import ShellKit
import UIKit
import UniformTypeIdentifiers

/// 头像选择与二维码（CONTRACT §3.10 `image.*`、`qr.*`）。
final class ImageDomain: ShellDomain {
    private struct Picked {
        let token: String
        let upload: Data
    }

    private let shell: Shell
    private var pickers: [ObjectIdentifier: AvatarPicker] = [:]
    /// 每个界面最近选的一张，留到下次选择或界面消失：上传失败后可以重试。
    private var picked: [ObjectIdentifier: Picked] = [:]

    init(_ shell: Shell) { self.shell = shell }

    func register(_ calls: CallTable) {
        calls.on(.imagePickAvatar) { [unowned self] request in try await pickAvatar(request) }
        calls.on(.imageAvatarData) { [unowned self] request in
            let token = try request.arguments.string("token")
            guard let image = picked[ObjectIdentifier(request.interface)], image.token == token else {
                throw BridgeFailure(.notFound, "the picked image is gone")
            }
            return ["data": .string(await Self.base64(image.upload))]
        }
        calls.on(.qrEncode) { [unowned self] request in
            guard let image = await Self.qrCode(try request.arguments.string("text")) else {
                throw shell.texts.failure(.invalidArgument, .appQrTooLong)
            }
            return ["dataUrl": .string(image)]
        }
        calls.on(.qrShare) { [unowned self] request in ["completed": .bool(try await shareQR(request))] }
    }

    func interfaceDidReset(_ interface: NshHost) {
        let id = ObjectIdentifier(interface)
        picked[id] = nil
        pickers[id]?.cancel()
    }

    /// 以文件而不是图片对象分享：对方收到的是原样的 PNG，文件名也由这里决定。
    private func shareQR(_ request: HostRequest) async throws -> Bool {
        let name = QRImage.fileName(try request.arguments.text("name"))
        guard let file = try await QRFile.write(try request.arguments.string("text"), name: name) else {
            throw shell.texts.failure(.invalidArgument, .appQrTooLong)
        }
        let result: Result<Bool, any Error>
        do {
            guard request.isCurrent else { throw BridgeFailure.cancelled }
            result = .success(await SharePanel.share([file], from: try request.presenter()))
        } catch {
            result = .failure(error)
        }
        await QRFile.remove(file)
        return try result.get()
    }

    private func pickAvatar(_ request: HostRequest) async throws -> JSONValue {
        let id = ObjectIdentifier(request.interface)
        guard pickers[id] == nil else { throw BridgeFailure(.conflict, "the photo picker is already open") }
        let picker = AvatarPicker()
        pickers[id] = picker
        defer { pickers[id] = nil }

        guard let provider = await picker.pick(from: try request.presenter()) else { throw BridgeFailure.cancelled }
        let image: AvatarImage?
        do {
            image = try await Self.load(provider)
        } catch {
            throw shell.texts.failure(error, .appPhotoUnavailable)
        }
        guard let image else { throw shell.texts.failure(.invalidArgument, .accountAvatarInvalid) }
        guard request.isCurrent else { throw BridgeFailure.cancelled }
        let token = UUID().uuidString.lowercased()
        picked[id] = Picked(token: token, upload: image.upload)
        return [
            "token": .string(token), "dataUrl": .string(image.previewDataURL),
            "width": .int(Int64(image.width)), "height": .int(Int64(image.height)),
        ]
    }

    /// 无法识别的图片 → nil。原图可能要先从 iCloud 下载。
    private static func load(_ provider: NSItemProvider) async throws -> AvatarImage? {
        try await withCheckedThrowingContinuation { continuation in
            _ = provider.loadFileRepresentation(forTypeIdentifier: UTType.image.identifier) { @Sendable url, error in
                // 在后台线程上回调；文件在返回后就被系统删除，所以在这里解码完。
                continuation.resume(
                    with: Result {
                        guard let url else { throw error ?? BridgeFailure(.ioError, "the photo is not available") }
                        return try AvatarImage(contentsOf: url)
                    })
            }
        }
    }

    @concurrent
    private static func base64(_ data: Data) async -> String { data.base64EncodedString() }

    @concurrent
    private static func qrCode(_ text: String) async -> String? { QRImage.dataURL(text) }
}

/// 分享用的二维码文件。每次放在单独的目录里：两个窗口可以同时分享同名的码。
private nonisolated enum QRFile {
    /// 文本超出二维码容量 → nil。
    @concurrent
    static func write(_ text: String, name: String) async throws -> URL? {
        guard let image = QRImage.png(text) else { return nil }
        let files = FileManager.default
        let directory = files.temporaryDirectory.appendingPathComponent("fluxdown-qr-\(UUID().uuidString)", isDirectory: true)
        try files.createDirectory(at: directory, withIntermediateDirectories: true)
        let file = directory.appendingPathComponent(name)
        do {
            try image.write(to: file)
        } catch {
            await remove(file)
            throw error
        }
        return file
    }

    @concurrent
    static func remove(_ file: URL) async {
        do {
            try FileManager.default.removeItem(at: file.deletingLastPathComponent())
        } catch {
            ShellLog.app.failure("remove the shared QR code", error)
        }
    }
}

/// 系统相册选择器，在独立进程里运行，只交回用户选中的一张，因此不需要相册权限。
private final class AvatarPicker: NSObject, PHPickerViewControllerDelegate, UIAdaptivePresentationControllerDelegate {
    private var controller: PHPickerViewController?
    private var continuation: CheckedContinuation<Void, Never>?
    private var provider: NSItemProvider?

    /// 用户取消 → nil。
    func pick(from presenter: UIViewController) async -> NSItemProvider? {
        var configuration = PHPickerConfiguration()
        configuration.filter = .images
        // 要原文件：转换成兼容格式由系统全尺寸进行，又慢又占内存，这里反正要缩小。
        configuration.preferredAssetRepresentationMode = .current
        let controller = PHPickerViewController(configuration: configuration)
        controller.delegate = self
        self.controller = controller
        await withCheckedContinuation { continuation in
            self.continuation = continuation
            presenter.present(controller, animated: true)
            controller.presentationController?.delegate = self
        }
        return provider
    }

    /// 发起选择的界面没有了。
    func cancel() { finish(nil) }

    func picker(_: PHPickerViewController, didFinishPicking results: [PHPickerResult]) {
        finish(results.first?.itemProvider)
    }

    /// 下滑关闭。
    func presentationControllerDidDismiss(_: UIPresentationController) { finish(nil) }

    private func finish(_ provider: NSItemProvider?) {
        guard let continuation else { return }
        self.continuation = nil
        self.provider = provider
        controller?.dismiss(animated: true)
        controller = nil
        continuation.resume()
    }
}
