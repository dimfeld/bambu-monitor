import SwiftUI

struct CameraPreview: View {
    let feed: CameraFeed
    let demo: Bool
    var body: some View {
        Color.black.aspectRatio(16 / 9, contentMode: .fit)
            .overlay { FrameView(feed: feed, fill: true) }
            .clipped()
            .overlay(alignment: .bottomTrailing) {
                Image(systemName: "arrow.up.left.and.arrow.down.right")
                    .font(.footnote.weight(.bold)).padding(10)
                    .background(.black.opacity(0.55), in: Circle()).padding(12)
            }
            .overlay(alignment: .topLeading) { CameraBadge(feed: feed, demo: demo).padding(12) }
            .foregroundStyle(.white)
    }
}

private struct FrameView: View {
    let feed: CameraFeed
    var fill = false
    var body: some View {
        if let frame = feed.image {
            Image(uiImage: frame).resizable().aspectRatio(contentMode: fill ? .fill : .fit)
                .accessibilityLabel("Printer camera")
        } else {
            VStack(spacing: 12) {
                ProgressView().tint(.white)
                Text(feed.message ?? "Connecting to camera").font(.callout)
            }.foregroundStyle(.white)
        }
    }
}

private struct CameraBadge: View {
    let feed: CameraFeed
    let demo: Bool
    var body: some View {
        if feed.image != nil {
            HStack(spacing: 6) {
                Circle().fill(feed.running ? Color.mint : .orange).frame(width: 7, height: 7)
                Text(feed.running ? (demo ? "Sample" : "Live") : "Last frame")
                    .font(.caption.weight(.semibold))
            }.padding(.horizontal, 10).padding(.vertical, 6)
                .background(.black.opacity(0.60), in: Capsule()).foregroundStyle(.white)
        }
    }
}

struct CameraView: View {
    let monitor: Monitor
    @State private var zoom: CGFloat = 1
    @GestureState private var scale: CGFloat = 1
    @State private var offset = CGSize.zero
    @GestureState private var drag = CGSize.zero

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()
            if monitor.client == nil || monitor.link == .unauthorized {
                ContentUnavailableView {
                    Label("Connect to the server", systemImage: "video.slash")
                } actions: {
                    Button("Settings") { monitor.screen = .settings }
                }
            } else if monitor.state?.camera.enabled == false {
                ContentUnavailableView(
                    "Camera disabled", systemImage: "video.slash",
                    description: Text("Enable the camera on the monitor server."))
            } else {
                GeometryReader { proxy in
                    let size = proxy.size
                    let factor = min(6, max(1, zoom * scale))
                    let position = bounded(
                        CGSize(width: offset.width + drag.width, height: offset.height + drag.height),
                        in: size, zoom: factor)
                    FrameView(feed: monitor.camera)
                        .frame(width: size.width, height: size.height).scaleEffect(factor).offset(position)
                        .contentShape(Rectangle())
                        .gesture(
                            MagnifyGesture()
                                .updating($scale) { value, scale, _ in scale = value.magnification }
                                .onEnded { value in
                                    zoom = min(6, max(1, zoom * value.magnification))
                                    offset = bounded(offset, in: size, zoom: zoom)
                                }
                        )
                        .simultaneousGesture(
                            DragGesture().updating($drag) { value, drag, _ in
                                drag = value.translation
                            }.onEnded { value in
                                offset = bounded(
                                    CGSize(
                                        width: offset.width + value.translation.width,
                                        height: offset.height + value.translation.height), in: size,
                                    zoom: zoom)
                            }
                        )
                        .onTapGesture(count: 2) {
                            withAnimation {
                                zoom = zoom > 1 ? 1 : 2.5
                                offset = .zero
                            }
                        }
                }.ignoresSafeArea()
            }
        }
        .overlay(alignment: .top) {
            HStack {
                CameraBadge(feed: monitor.camera, demo: monitor.state?.printerId == "mock-a1")
                Spacer()
                Button {
                    monitor.screen = .dashboard
                } label: {
                    Image(systemName: "xmark").font(.body.bold()).frame(width: 44, height: 44)
                        .background(.black.opacity(0.55), in: Circle())
                }.accessibilityLabel("Close camera")
            }.padding(.horizontal, 18).padding(.top, 8).foregroundStyle(.white)
        }
        .overlay(alignment: .bottom) {
            if monitor.camera.image != nil, let message = monitor.camera.message {
                Text(message).font(.callout).padding(12).background(.black.opacity(0.7), in: Capsule())
                    .padding()
            }
        }
        .environment(\.colorScheme, .dark)
        .toolbar(.hidden, for: .tabBar)
        .statusBarHidden()
    }

    private func bounded(_ point: CGSize, in size: CGSize, zoom: CGFloat) -> CGSize {
        guard let image = monitor.camera.image, image.size.width > 0, image.size.height > 0 else {
            return .zero
        }
        let fit = min(size.width / image.size.width, size.height / image.size.height)
        let x = max(0, (image.size.width * fit * zoom - size.width) / 2)
        let y = max(0, (image.size.height * fit * zoom - size.height) / 2)
        return CGSize(width: min(x, max(-x, point.width)), height: min(y, max(-y, point.height)))
    }
}
