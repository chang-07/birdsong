import SwiftUI
import WebKit

struct HTMLEmailView: NSViewRepresentable {
    let html: String
    @Binding var height: CGFloat

    func makeCoordinator() -> Coordinator { Coordinator(height: $height) }

    func makeNSView(context: Context) -> PassthroughWebView {
        let config = WKWebViewConfiguration()
        config.defaultWebpagePreferences.allowsContentJavaScript = false
        config.websiteDataStore = .nonPersistent()
        let view = PassthroughWebView(frame: .zero, configuration: config)
        view.navigationDelegate = context.coordinator
        view.setValue(false, forKey: "drawsBackground")
        view.underPageBackgroundColor = .white
        return view
    }

    func updateNSView(_ view: PassthroughWebView, context: Context) {
        let zoom = Zoom.shared.factor
        if view.pageZoom != zoom { view.pageZoom = zoom }
        guard context.coordinator.loaded != html else { return }
        context.coordinator.loaded = html
        view.loadHTMLString(Self.document(html), baseURL: nil)
    }

    static func document(_ html: String) -> String {
        let css = """
        <meta name="viewport" content="width=device-width, initial-scale=1">
        <meta name="color-scheme" content="light only">
        <style>
        html, body { margin: 0 !important; padding: 0; background: #fff; color: #37352F;
          font: 14px/1.55 -apple-system, BlinkMacSystemFont, "Helvetica Neue", sans-serif;
          overflow: hidden; word-wrap: break-word; }
        body > * { max-width: 100% !important; }
        img { max-width: 100% !important; height: auto; }
        table { max-width: 100% !important; }
        a { color: #2383E2; }
        pre { white-space: pre-wrap; }
        </style>
        """
        if let head = html.range(of: "<head[^>]*>", options: [.regularExpression, .caseInsensitive]) {
            var out = html
            out.insert(contentsOf: css, at: head.upperBound)
            return out
        }
        return "<!doctype html><html><head>\(css)</head><body>\(html)</body></html>"
    }

    final class Coordinator: NSObject, WKNavigationDelegate {
        var height: Binding<CGFloat>
        var loaded: String?

        init(height: Binding<CGFloat>) { self.height = height }

        func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
            measure(webView)
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.6) { self.measure(webView) }
            DispatchQueue.main.asyncAfter(deadline: .now() + 2) { self.measure(webView) }
        }

        private func measure(_ webView: WKWebView) {
            webView.evaluateJavaScript("Math.max(document.body.scrollHeight, document.documentElement.scrollHeight)") { value, _ in
                guard let h = value as? CGFloat, h > 0 else { return }
                if abs(self.height.wrappedValue - h) > 1 { self.height.wrappedValue = h }
            }
        }

        func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction,
                     decisionHandler: @escaping @MainActor (WKNavigationActionPolicy) -> Void) {
            if action.navigationType == .linkActivated, let url = action.request.url {
                NSWorkspace.shared.open(url)
                decisionHandler(.cancel)
                return
            }
            decisionHandler(.allow)
        }
    }
}

final class PassthroughWebView: WKWebView {
    override func scrollWheel(with event: NSEvent) {
        nextResponder?.scrollWheel(with: event)
    }
}
