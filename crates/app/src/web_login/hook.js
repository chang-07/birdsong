// Runs in the sign-in page at document start, before the page's own scripts. It reports
// the request headers and body fields the bridge asked for, and nothing else.
(() => {
  const rules = __RULES__;
  const handler = window.webkit?.messageHandlers?.__HANDLER__;
  if (!handler || !rules.length) return;
  const stringify = JSON.stringify;
  const parse = JSON.parse;
  const post = handler.postMessage.bind(handler);
  for (const r of rules) {
    try { r.re = new RegExp(r.url); } catch { r.re = null; }
  }
  const absolute = (url) => { try { return new URL(url, document.baseURI).href; } catch { return ""; } };
  const matching = (url) => rules.filter((r) => r.re && r.re.test(url));
  const last = new Map();
  const report = (rule, value) => {
    if (typeof value !== "string" || !value || last.get(rule) === value) return;
    last.set(rule, value);
    post(stringify({ kind: "value", field: rule.field, source: rule.source, value }));
  };
  const seenUrl = new Set();

  const headers = (hits, url, get) => {
    for (const r of hits) {
      if (r.type !== "request_header") continue;
      if (r.name === "cookie") {
        // Script can't see Cookie. The app builds it from the cookie store for this URL.
        if (!seenUrl.has(r) && seenUrl.add(r)) post(stringify({ kind: "url", field: r.field, source: r.source, value: url }));
        continue;
      }
      report(r, get(r.name) || (r.name === "user-agent" ? navigator.userAgent : ""));
    }
  };

  const fromText = (text, name) => {
    try {
      const v = parse(text)?.[name];
      if (v !== undefined && v !== null) return typeof v === "string" ? v : stringify(v);
    } catch {}
    const part = text.split(/\r?\n--/).find((p) => p.includes(`name="${name}"`));
    if (part) return part.split(/\r?\n\r?\n/).slice(1).join("\n\n").replace(/\r?\n$/, "");
    try { return new URLSearchParams(text).get(name) || ""; } catch { return ""; }
  };
  const body = async (hits, data) => {
    const want = hits.filter((r) => r.type === "request_body");
    if (!want.length || !data) return;
    let get;
    if (data instanceof FormData || data instanceof URLSearchParams) {
      get = (name) => data.get(name);
    } else {
      const text = typeof data === "string" ? data : await new Response(data).text();
      get = (name) => fromText(text, name);
    }
    for (const r of want) report(r, get(r.name));
  };
  const quietly = (f) => { try { const p = f(); p?.catch?.(() => {}); } catch {} };

  const realFetch = window.fetch;
  if (realFetch) {
    window.fetch = function (input, init) {
      quietly(() => {
        const request = input instanceof Request ? input : null;
        const url = absolute(request ? request.url : String(input));
        const hits = matching(url);
        if (!hits.length) return;
        const own = new Headers(init?.headers ?? request?.headers ?? {});
        headers(hits, url, (name) => own.get(name));
        if (init?.body) return body(hits, init.body);
        if (request && !request.bodyUsed && hits.some((r) => r.type === "request_body")) {
          return request.clone().text().then((text) => body(hits, text));
        }
      });
      return realFetch.apply(this, arguments);
    };
  }

  const proto = XMLHttpRequest.prototype;
  const { open, setRequestHeader, send } = proto;
  const calls = new WeakMap();
  proto.open = function (method, url) {
    quietly(() => calls.set(this, { url: absolute(String(url)), headers: new Headers() }));
    return open.apply(this, arguments);
  };
  proto.setRequestHeader = function (name, value) {
    quietly(() => calls.get(this)?.headers.append(name, value));
    return setRequestHeader.apply(this, arguments);
  };
  proto.send = function (data) {
    quietly(() => {
      const call = calls.get(this);
      const hits = call ? matching(call.url) : [];
      if (!hits.length) return;
      headers(hits, call.url, (name) => call.headers.get(name));
      return body(hits, data);
    });
    return send.apply(this, arguments);
  };

  const beacon = navigator.sendBeacon;
  if (beacon) {
    navigator.sendBeacon = function (url, data) {
      quietly(() => {
        const href = absolute(String(url));
        const hits = matching(href);
        headers(hits, href, () => "");
        return body(hits, data);
      });
      return beacon.apply(this, arguments);
    };
  }

  const form = (el, submitter) => quietly(() => {
    const hits = matching(absolute(submitter?.formAction || el.action));
    if (hits.length) return body(hits, new FormData(el));
  });
  window.addEventListener("submit", (e) => form(e.target, e.submitter), true);
  const submit = HTMLFormElement.prototype.submit;
  HTMLFormElement.prototype.submit = function () {
    form(this);
    return submit.apply(this, arguments);
  };
})();
