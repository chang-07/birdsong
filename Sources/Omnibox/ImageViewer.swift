import SwiftUI
import AppKit
import OmniboxKit

/// Holds the image the user has clicked into, so ThreadView can lay a full-size
/// viewer over the whole conversation. A single shared instance because only one
/// image is ever inspected at a time.
@MainActor
@Observable
final class ImageInspector {
    static let shared = ImageInspector()

    struct Item: Identifiable {
        let id = UUID()
        let image: NSImage
        let attachment: Attachment
    }

    var item: Item?

    func present(_ image: NSImage, attachment: Attachment) {
        item = Item(image: image, attachment: attachment)
    }

    func dismiss() { item = nil }
}

/// A full-resolution, zoomable image viewer shown over the conversation.
/// Pinch or the +/- keys zoom; scroll pans; double-click toggles fit/zoom;
/// Esc or a click on the backdrop closes.
struct ImageViewerOverlay: View {
    let item: ImageInspector.Item
    var onClose: () -> Void

    @State private var zoom: CGFloat = 1
    @GestureState private var pinch: CGFloat = 1

    private var scale: CGFloat { min(max(zoom * pinch, 1), 8) }

    var body: some View {
        ZStack {
            Rectangle()
                .fill(.black.opacity(0.85))
                .ignoresSafeArea()
                .onTapGesture { onClose() }

            GeometryReader { geo in
                ScrollView([.horizontal, .vertical], showsIndicators: scale > 1) {
                    Image(nsImage: item.image)
                        .resizable()
                        .interpolation(.high)
                        .aspectRatio(contentMode: .fit)
                        .frame(width: geo.size.width * scale, height: geo.size.height * scale)
                        .frame(minWidth: geo.size.width, minHeight: geo.size.height)
                        .onTapGesture(count: 2) {
                            withAnimation(.easeOut(duration: 0.18)) { zoom = zoom > 1 ? 1 : 2.5 }
                        }
                }
                .scrollDisabled(scale <= 1)
                .gesture(
                    MagnificationGesture()
                        .updating($pinch) { value, state, _ in state = value }
                        .onEnded { value in zoom = min(max(zoom * value, 1), 8) }
                )
            }
            .padding(.top, 44)

            toolbar
        }
        .onExitCommand { onClose() }
    }

    private var toolbar: some View {
        VStack {
            HStack(spacing: 6) {
                Text(displayName)
                    .font(.system(size: 14, weight: .medium))
                    .foregroundStyle(.white.opacity(0.9))
                    .lineLimit(1)
                    .padding(.leading, 4)

                Spacer(minLength: 12)

                toolButton("Copy", "doc.on.doc") { copyImage(item.image) }
                toolButton("Preview", "arrow.up.forward.app") { openInPreview(item.attachment) }
                toolButton("Save", "square.and.arrow.down") { saveImage(item.attachment) }
                toolButton("Close", "xmark") { onClose() }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
            .background(.black.opacity(0.35))

            Spacer()
        }
    }

    private func toolButton(_ label: String, _ symbol: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Label(label, systemImage: symbol)
                .labelStyle(.iconOnly)
                .font(.system(size: 15, weight: .medium))
                .foregroundStyle(.white)
                .frame(width: 30, height: 26)
                .background(RoundedRectangle(cornerRadius: 6).fill(.white.opacity(0.12)))
        }
        .buttonStyle(.plain)
        .help(label)
    }

    private var displayName: String {
        let name = item.attachment.filename
        return name.isEmpty ? "Image" : name
    }
}

// MARK: - Actions shared by the inline context menu and the viewer toolbar

@MainActor
func copyImage(_ image: NSImage) {
    NSPasteboard.general.clearContents()
    NSPasteboard.general.writeObjects([image])
}

@MainActor
func openInPreview(_ attachment: Attachment) {
    guard let url = MediaDirectory.shared.fileURL(for: attachment) else { return }
    NSWorkspace.shared.open(url)
}

@MainActor
func revealInFinder(_ attachment: Attachment) {
    guard let url = MediaDirectory.shared.fileURL(for: attachment) else { return }
    NSWorkspace.shared.activateFileViewerSelecting([url])
}

@MainActor
func saveImage(_ attachment: Attachment) {
    guard let source = MediaDirectory.shared.fileURL(for: attachment) else { return }
    let panel = NSSavePanel()
    panel.nameFieldStringValue = suggestedFilename(for: attachment, like: source)
    panel.canCreateDirectories = true
    panel.begin { response in
        guard response == .OK, let destination = panel.url else { return }
        try? FileManager.default.removeItem(at: destination)
        try? FileManager.default.copyItem(at: source, to: destination)
    }
}

/// A filename that ends in the real extension, so Finder and Preview treat the
/// saved copy as the image it is even when the message body had no extension.
private func suggestedFilename(for attachment: Attachment, like cached: URL) -> String {
    let ext = cached.pathExtension.isEmpty ? "png" : cached.pathExtension
    var base = attachment.filename.isEmpty ? "image" : attachment.filename
    if (base as NSString).pathExtension.lowercased() == ext.lowercased() { return base }
    base = (base as NSString).deletingPathExtension
    if base.isEmpty { base = "image" }
    return "\(base).\(ext)"
}
