//! The WebKit half of `web_login`. Everything here runs on the main thread.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ptr::NonNull;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use birdsong_bridge_client::{CookieRequest, InitialCookie};
use block2::{DynBlock, RcBlock};
use gpui_kit::AsyncApp;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSBackingStoreType, NSEvent, NSEventModifierFlags, NSWindow, NSWindowDelegate, NSWindowStyleMask};
use objc2_foundation::{
    NSArray, NSDictionary, NSError, NSHTTPCookie, NSHTTPCookieDomain, NSHTTPCookieName, NSHTTPCookiePath, NSHTTPCookieSecure,
    NSHTTPCookieValue, NSNotification, NSNumber, NSObject, NSPoint, NSProcessInfo, NSRect, NSSize, NSString, NSURL, NSURLRequest,
};
use objc2_web_kit::{
    WKContentWorld, WKInactiveSchedulingPolicy, WKNavigation, WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate,
    WKScriptMessage, WKScriptMessageHandler, WKUIDelegate, WKUserContentController, WKUserScript, WKUserScriptInjectionTime, WKWebView,
    WKWebViewConfiguration, WKWebsiteDataStore, WKWindowFeatures,
};

use super::{Agent, Closed, Cookie, HANDLER, Harvest, agent, extract_script, text, window_title};

const POLL: Duration = Duration::from_millis(300);
/// Optional values often arrive just after the required ones.
const GRACE: Duration = Duration::from_millis(1500);
const HIDDEN_LIMIT: Duration = Duration::from_secs(90);

struct Shared {
    title: String,
    harvest: RefCell<Harvest>,
    closed: Cell<bool>,
    /// Some page finished loading, so later failures are the site's own business.
    loaded: Cell<bool>,
    failure: RefCell<Option<String>>,
    main: RefCell<Option<Page>>,
    popups: RefCell<Vec<Page>>,
}

#[derive(Clone)]
struct Page {
    view: Retained<WKWebView>,
    /// None for a hidden page.
    window: Option<Retained<LoginWindow>>,
}

impl Page {
    fn address(&self) -> Option<String> {
        unsafe { self.view.URL() }.and_then(|u| u.absoluteString()).map(|s| s.to_string())
    }

    fn shut(&self) {
        unsafe {
            self.view.stopLoading();
            self.view.setNavigationDelegate(None);
            self.view.setUIDelegate(None);
        }
        if let Some(w) = &self.window {
            w.setDelegate(None);
            w.close();
        }
    }
}

impl Shared {
    fn is_main(&self, view: &WKWebView) -> bool {
        self.main.borrow().as_ref().is_some_and(|p| std::ptr::eq(&*p.view, view))
    }

    fn close_popup(&self, matches: impl Fn(&Page) -> bool) {
        let found = {
            let mut popups = self.popups.borrow_mut();
            popups.iter().position(&matches).map(|i| popups.remove(i))
        };
        if let Some(p) = found {
            p.shut();
        }
    }

    fn pages(&self) -> Vec<Page> {
        self.main.borrow().iter().chain(self.popups.borrow().iter()).cloned().collect()
    }
}

define_class!(
    // SAFETY: NSWindow allows subclassing, and this class has no Drop or ivars.
    #[unsafe(super(NSWindow, objc2_app_kit::NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    struct LoginWindow;

    impl LoginWindow {
        /// Birdsong has no Edit menu, so nothing else would turn ⌘V into a paste here.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> Bool {
            if self.shortcut(event) {
                return true.into();
            }
            unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }
    }
);

impl LoginWindow {
    /// Runs the editing shortcuts. False leaves the key to the page and the menus.
    fn shortcut(&self, event: &NSEvent) -> bool {
        let mods = event.modifierFlags() & NSEventModifierFlags::DeviceIndependentFlagsMask;
        if !mods.contains(NSEventModifierFlags::Command) || mods.intersects(NSEventModifierFlags::Control | NSEventModifierFlags::Option) {
            return false;
        }
        let key = event.charactersIgnoringModifiers().map(|s| s.to_string().to_lowercase()).unwrap_or_default();
        let action: Sel = match (key.as_str(), mods.contains(NSEventModifierFlags::Shift)) {
            ("x", false) => sel!(cut:),
            ("c", false) => sel!(copy:),
            ("v", false) => sel!(paste:),
            ("a", false) => sel!(selectAll:),
            ("z", false) => sel!(undo:),
            ("z", true) => sel!(redo:),
            ("r", false) => sel!(reload:),
            ("w", false) => {
                self.performClose(None);
                return true;
            }
            _ => return false,
        };
        // Not NSApplication's sendAction: that can reach GPUI's app delegate, which takes
        // these same actions but crashes on a sender that isn't a menu item.
        // SAFETY: standard responder actions, which allow a nil sender.
        self.firstResponder().is_some_and(|r| unsafe { r.tryToPerform_with(action, None) })
    }

    fn open(size: NSSize, title: &str, view: &WKWebView, delegate: &Delegate, mtm: MainThreadMarker) -> Retained<Self> {
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable;
        let this = Self::alloc(mtm).set_ivars(());
        // SAFETY: NSWindow's designated initializer, with releasing on close turned off below.
        let window: Retained<Self> = unsafe {
            msg_send![super(this), initWithContentRect: NSRect::new(NSPoint::new(0., 0.), size),
                styleMask: style, backing: NSBackingStoreType::Buffered, defer: false]
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str(title));
        window.setContentMinSize(NSSize::new(380., 420.));
        window.setContentView(Some(view));
        window.setDelegate(Some(ProtocolObject::from_ref(delegate)));
        window.center();
        window.makeKeyAndOrderFront(None);
        window.makeFirstResponder(Some(view));
        window
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and this class has no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Rc<Shared>]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, notification: &NSNotification) {
            let shared = self.ivars();
            let Some(object) = notification.object() else { return };
            let closing: *const AnyObject = &*object;
            let is = |p: &Page| p.window.as_ref().is_some_and(|w| std::ptr::eq(Retained::as_ptr(w).cast::<AnyObject>(), closing));
            if shared.main.borrow().as_ref().is_some_and(is) {
                shared.closed.set(true);
            } else {
                shared.close_popup(is);
            }
        }
    }

    unsafe impl WKScriptMessageHandler for Delegate {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn did_receive_script_message(&self, _: &WKUserContentController, message: &WKScriptMessage) {
            // Frames inside a page (ads, widgets) have no say in this.
            if !unsafe { message.frameInfo().isMainFrame() } {
                return;
            }
            if let Ok(body) = unsafe { message.body() }.downcast::<NSString>() {
                self.ivars().harvest.borrow_mut().message(&body.to_string());
            }
        }
    }

    unsafe impl WKNavigationDelegate for Delegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_policy(&self, view: &WKWebView, action: &WKNavigationAction, decide: &DynBlock<dyn Fn(WKNavigationActionPolicy)>) {
            let allow = self.allows(view, action);
            decide.call((if allow { WKNavigationActionPolicy::Allow } else { WKNavigationActionPolicy::Cancel },));
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish(&self, _: &WKWebView, _: Option<&WKNavigation>) {
            self.ivars().loaded.set(true);
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn did_fail(&self, view: &WKWebView, _: Option<&WKNavigation>, error: &NSError) {
            let shared = self.ivars();
            // -999: replaced by another load. 102: we stopped it ourselves.
            if shared.loaded.get() || !shared.is_main(view) || matches!(error.code(), -999 | 102) {
                return;
            }
            *shared.failure.borrow_mut() = Some(error.localizedDescription().to_string());
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn did_terminate(&self, view: &WKWebView) {
            unsafe { view.reload() };
        }
    }

    unsafe impl WKUIDelegate for Delegate {
        /// `window.open`, which "Sign in with…" buttons use. The page that opened it keeps
        /// a handle to it, so it must use the configuration WebKit hands over.
        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create_web_view(
            &self,
            opener: &WKWebView,
            configuration: &WKWebViewConfiguration,
            _: &WKNavigationAction,
            features: &WKWindowFeatures,
        ) -> Option<Retained<WKWebView>> {
            self.popup(opener, configuration, features)
        }

        #[unsafe(method(webViewDidClose:))]
        fn did_close(&self, view: &WKWebView) {
            self.ivars().close_popup(|p| std::ptr::eq(&*p.view, view));
        }
    }
);

impl Delegate {
    fn new(shared: Rc<Shared>, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(shared);
        unsafe { msg_send![super(this), init] }
    }

    fn popup(&self, opener: &WKWebView, configuration: &WKWebViewConfiguration, features: &WKWindowFeatures) -> Option<Retained<WKWebView>> {
        let shared = self.ivars();
        // A hidden page must stay hidden.
        shared.main.borrow().as_ref()?.window.as_ref()?;
        let mtm = self.mtm();
        let side = |n: Option<Retained<NSNumber>>, default: f64, max: f64| n.map_or(default, |n| n.doubleValue()).clamp(420., max);
        let size = unsafe { NSSize::new(side(features.width(), 520., 1100.), side(features.height(), 680., 800.)) };
        let view = web_view(size, configuration, self, mtm);
        unsafe { view.setCustomUserAgent(opener.customUserAgent().filter(|u| !u.is_empty()).as_deref()) };
        let window = LoginWindow::open(size, &shared.title, &view, self, mtm);
        shared.popups.borrow_mut().push(Page { view: view.clone(), window: Some(window) });
        Some(view)
    }

    fn allows(&self, view: &WKWebView, action: &WKNavigationAction) -> bool {
        let shared = self.ivars();
        let request = unsafe { action.request() };
        let Some(address) = request.URL().and_then(|u| u.absoluteString()).map(|s| s.to_string()) else { return true };
        let in_page = address.starts_with("about:") || address.starts_with("blob:") || address.starts_with("data:");
        let web = address.starts_with("https://") || address.starts_with("http://");
        // No target frame means a new window, which WebKit asks about separately.
        let top = unsafe { action.targetFrame() }.is_some_and(|f| unsafe { f.isMainFrame() });
        if top {
            let headers = request.allHTTPHeaderFields().map(|h| {
                let (names, values) = h.to_vecs();
                names.iter().zip(values).map(|(k, v)| (k.to_string(), v.to_string())).collect::<HashMap<_, _>>()
            });
            let mut harvest = shared.harvest.borrow_mut();
            if harvest.navigation(&address, &headers.unwrap_or_default()) {
                if shared.is_main(view) {
                    harvest.visit(&address);
                }
                return false;
            }
        }
        // Links into other apps (slack:, fb-messenger:) would leave the sign-in.
        web || in_page
    }
}

fn web_view(size: NSSize, configuration: &WKWebViewConfiguration, delegate: &Delegate, mtm: MainThreadMarker) -> Retained<WKWebView> {
    let frame = NSRect::new(NSPoint::new(0., 0.), size);
    unsafe {
        let view = WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, configuration);
        view.setNavigationDelegate(Some(ProtocolObject::from_ref(delegate)));
        view.setUIDelegate(Some(ProtocolObject::from_ref(delegate)));
        view.setAllowsBackForwardNavigationGestures(true);
        view
    }
}

/// Closes every window and lets go of the pages when the login ends, fails or is dropped.
struct Session {
    shared: Rc<Shared>,
    controller: Retained<WKUserContentController>,
    _delegate: Retained<Delegate>,
}

impl Drop for Session {
    fn drop(&mut self) {
        let pages = self.shared.pages();
        self.shared.popups.borrow_mut().clear();
        self.shared.main.borrow_mut().take();
        unsafe {
            self.controller.removeAllScriptMessageHandlers();
            self.controller.removeAllUserScripts();
        }
        for p in pages {
            p.shut();
        }
    }
}

pub(super) async fn run(request: CookieRequest, title: String, cx: &mut AsyncApp) -> anyhow::Result<HashMap<String, String>> {
    let Some(mtm) = MainThreadMarker::new() else { anyhow::bail!("The sign-in window must open on the main thread.") };
    let url = NSURL::URLWithString(&NSString::from_str(&request.url)).ok_or_else(|| anyhow::anyhow!("This sign-in page isn't supported."))?;
    let harvest = Harvest::new(&request)?;
    let timer = cx.background_executor().clone();

    let store = unsafe { WKWebsiteDataStore::nonPersistentDataStore(mtm) };
    let jar = unsafe { store.httpCookieStore() };
    let configuration = unsafe { WKWebViewConfiguration::new(mtm) };
    let controller = unsafe { configuration.userContentController() };
    let agent = agent(&request);
    unsafe {
        configuration.setWebsiteDataStore(&store);
        let preferences = configuration.preferences();
        preferences.setJavaScriptCanOpenWindowsAutomatically(true);
        if request.hidden {
            preferences.setInactiveSchedulingPolicy(WKInactiveSchedulingPolicy::None);
        }
        if agent == Agent::Safari {
            configuration.setApplicationNameForUserAgent(Some(&NSString::from_str(&safari_suffix())));
        }
    }
    let script = |source: &str, time: WKUserScriptInjectionTime| unsafe {
        let s = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(WKUserScript::alloc(mtm), &NSString::from_str(source), time, true);
        controller.addUserScript(&s);
    };
    if let Some(hook) = harvest.hook() {
        script(&hook, WKUserScriptInjectionTime::AtDocumentStart);
    }
    if let Some(js) = text(&request.init_js) {
        script(js, WKUserScriptInjectionTime::AtDocumentStart);
    }
    if let Some(js) = text(&request.extract_js) {
        script(&extract_script(js), WKUserScriptInjectionTime::AtDocumentEnd);
    }
    let probe = NSString::from_str(&probe_script(&harvest.local_keys()));

    let shared = Rc::new(Shared {
        title,
        harvest: RefCell::new(harvest),
        closed: Cell::new(false),
        loaded: Cell::new(false),
        failure: RefCell::new(None),
        main: RefCell::new(None),
        popups: RefCell::new(Vec::new()),
    });
    let delegate = Delegate::new(shared.clone(), mtm);
    unsafe { controller.addScriptMessageHandler_name(ProtocolObject::from_ref(&*delegate), &NSString::from_str(HANDLER)) };
    let session = Session { shared: shared.clone(), controller: controller.clone(), _delegate: delegate.clone() };

    let cookies: Vec<_> = request.initial_cookies.iter().filter_map(native_cookie).collect();
    let pending = Rc::new(Cell::new(cookies.len()));
    for c in &cookies {
        let pending = pending.clone();
        let done = RcBlock::new(move || pending.set(pending.get().saturating_sub(1)));
        unsafe { jar.setCookie_completionHandler(c, Some(&done)) };
    }
    let begun = Instant::now();
    while pending.get() > 0 && begun.elapsed() < Duration::from_secs(5) {
        timer.timer(Duration::from_millis(20)).await;
    }

    let size = NSSize::new(920., 720.);
    let view = web_view(size, &configuration, &delegate, mtm);
    if let Agent::Custom(ua) = &agent {
        unsafe { view.setCustomUserAgent(Some(&NSString::from_str(ua))) };
    }
    let window = (!request.hidden).then(|| {
        let title = window_title(Some(&request.url), &shared.title);
        LoginWindow::open(size, &title, &view, &delegate, mtm)
    });
    *shared.main.borrow_mut() = Some(Page { view: view.clone(), window });
    unsafe { view.loadRequest(&NSURLRequest::requestWithURL(&url)) };

    let begun = Instant::now();
    let mut ready: Option<Instant> = None;
    let mut values = HashMap::new();
    loop {
        timer.timer(POLL).await;
        if let Some(why) = shared.failure.borrow_mut().take() {
            anyhow::bail!("The sign-in page didn't open. {why}");
        }
        // Once everything is in hand the page may move on or close itself.
        if let Some(since) = ready
            && (since.elapsed() >= GRACE || shared.closed.get())
        {
            break;
        }
        if shared.closed.get() {
            return Err(Closed.into());
        }
        if request.hidden && begun.elapsed() > HIDDEN_LIMIT {
            anyhow::bail!("The sign-in page took too long to answer.");
        }
        for p in shared.pages() {
            if let Some(w) = &p.window {
                let title = window_title(p.address().as_deref(), &shared.title);
                if w.title().to_string() != title {
                    w.setTitle(&NSString::from_str(&title));
                }
            }
        }
        read_cookies(&jar, &shared);
        read_page(&view, &probe, &shared, mtm);
        let harvest = shared.harvest.borrow();
        if let Some(found) = harvest.complete(false) {
            ready.get_or_insert_with(Instant::now);
            values.extend(found);
            if harvest.complete(true).is_some() {
                break;
            }
        }
    }
    drop(session);
    Ok(values)
}

fn read_cookies(jar: &objc2_web_kit::WKHTTPCookieStore, shared: &Rc<Shared>) {
    let shared: Weak<Shared> = Rc::downgrade(shared);
    let done = RcBlock::new(move |list: NonNull<NSArray<NSHTTPCookie>>| {
        let Some(shared) = shared.upgrade() else { return };
        // SAFETY: WebKit passes a live array for the length of the call.
        let cookies = unsafe { list.as_ref() }
            .iter()
            .map(|c| Cookie {
                name: c.name().to_string(),
                value: c.value().to_string(),
                domain: c.domain().to_string(),
                path: c.path().to_string(),
                secure: c.isSecure(),
            })
            .collect();
        shared.harvest.borrow_mut().cookies = cookies;
    });
    unsafe { jar.getAllCookies(&done) };
}

/// Reads local storage and the user agent from a script world of our own, where the page
/// can't have replaced `localStorage`.
fn read_page(view: &WKWebView, probe: &NSString, shared: &Rc<Shared>, mtm: MainThreadMarker) {
    if let Some(address) = unsafe { view.URL() }.and_then(|u| u.absoluteString()) {
        shared.harvest.borrow_mut().visit(&address.to_string());
    }
    let shared: Weak<Shared> = Rc::downgrade(shared);
    let done = RcBlock::new(move |result: *mut AnyObject, _: *mut NSError| {
        let Some(shared) = shared.upgrade() else { return };
        // SAFETY: null or a live object for the length of the call.
        let json = unsafe { result.as_ref() }.and_then(|r| r.downcast_ref::<NSString>()).map(|s| s.to_string());
        if let Some(json) = json {
            shared.harvest.borrow_mut().probed(&json);
        }
    });
    unsafe {
        let world = WKContentWorld::defaultClientWorld(mtm);
        view.evaluateJavaScript_inFrame_inContentWorld_completionHandler(probe, None, &world, Some(&done));
    }
}

fn probe_script(keys: &[String]) -> String {
    let keys = serde_json::Value::from(keys.to_vec());
    format!(
        "(() => {{ const local = {{}}; for (const k of {keys}) {{ try {{ const v = localStorage.getItem(k); if (v) local[k] = v; }} catch {{}} }} \
         return JSON.stringify({{ url: location.href, agent: navigator.userAgent, local }}); }})()"
    )
}

/// Safari's version follows the system's: 18 on macOS 15, then the same number from 26.
fn safari_suffix() -> String {
    let major = NSProcessInfo::processInfo().operatingSystemVersion().majorVersion;
    let safari = if major >= 26 { major } else { major + 3 };
    format!("Version/{safari}.0 Safari/605.1.15")
}

fn native_cookie(c: &InitialCookie) -> Option<Retained<NSHTTPCookie>> {
    let string = |s: &str| NSString::from_str(s);
    let http_only = string("HttpOnly");
    let yes = string("TRUE");
    let (name, value, domain) = (string(&c.name), string(&c.value), string(&c.domain));
    let path = string(text(&c.path).unwrap_or("/"));
    // SAFETY: constants from Foundation, and every value is a string as they require.
    unsafe {
        let mut keys: Vec<&NSString> = vec![NSHTTPCookieName, NSHTTPCookieValue, NSHTTPCookieDomain, NSHTTPCookiePath];
        let mut values: Vec<&AnyObject> = vec![&name, &value, &domain, &path];
        if c.secure {
            keys.push(NSHTTPCookieSecure);
            values.push(&yes);
        }
        if c.http_only {
            keys.push(&http_only);
            values.push(&yes);
        }
        NSHTTPCookie::cookieWithProperties(&NSDictionary::from_slices(&keys, &values))
    }
}
