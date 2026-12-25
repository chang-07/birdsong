package helper

import (
	"strings"
	"testing"

	"maunium.net/go/mautrix/bridgev2/networkid"
	"maunium.net/go/mautrix/event"
)

func TestPlainText(t *testing.T) {
	carol := `<a href="https://matrix.to/#/` + string(ghostUserID("carol")) + `">Carol</a>`
	for html, want := range map[string]string{
		`<strong>a</strong> <em>b</em> <del>c</del> <code>d</code>`: "a b c d",
		`<h1>Title</h1><p>Text</p>`:                                 "Title\n\nText",
		`one<br>two`:                                                "one\ntwo",
		`Hi ` + carol + `!`:                                         "Hi @Carol!",
		`<a href="https://x.org/">x.org</a>`:                        "x.org",
		`<a href="https://x.org/a?b=1&amp;c=2">here</a>`:            "here (https://x.org/a?b=1&c=2)",
		`<a href="mailto:a@b.c">a@b.c</a>`:                          "a@b.c",
		`<ul><li>a</li><li>b</li></ul>`:                             "* a\n* b",
		`<ol><li>a</li><li>b</li></ol>`:                             "1. a\n2. b",
		`<blockquote>q</blockquote>r`:                               "> q\nr",
		`<pre><code class="language-go">x := 1
y</code></pre>`: "x := 1\ny",
		`<img data-mx-emoticon src="mxc://a/b" alt=":wave:">`: ":wave:",
		`1 &lt; 2 &amp;&amp; 3`:                               "1 < 2 && 3",
	} {
		got := plainText(&event.MessageEventContent{Body: "fallback", Format: event.FormatHTML, FormattedBody: html})
		if strings.ReplaceAll(got, "\n\n\n", "\n\n") != want {
			t.Errorf("%s\n got %q\nwant %q", html, got, want)
		}
	}
	if got := plainText(&event.MessageEventContent{Body: "a < b"}); got != "a < b" {
		t.Errorf("plain body: %q", got)
	}
}

func TestLocation(t *testing.T) {
	text, files := convertContent(&event.MessageEventContent{MsgType: event.MsgLocation, Body: "Café", GeoURI: "geo:1.5,2.5;u=3"}, false)
	if text != "Café\nhttps://maps.apple.com/?ll=1.5,2.5" || len(files) != 0 {
		t.Errorf("%q %v", text, files)
	}
}

func TestIDs(t *testing.T) {
	for _, userID := range []networkid.UserID{"1", "+15551234567", "a:b/c@d", "\x00\xff"} {
		if got, ok := parseGhostUserID(ghostUserID(userID)); !ok || got != userID {
			t.Errorf("%q became %q", userID, got)
		}
	}
	if _, ok := parseGhostUserID(myUserID); ok {
		t.Error("I am no ghost")
	}
	if hashID("!", "a", "bc") == hashID("!", "ab", "c") {
		t.Error("ids collide")
	}
}

func TestClean(t *testing.T) {
	for _, secret := range []string{
		`request "my message" failed`, "open https://host/path?token=abc", "user 15551234567@s.whatsapp.net", "+1 (555) 123-4567 is busy",
		"code 123456", "token eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9", "'quoted text'",
	} {
		got := clean(secret)
		for _, part := range []string{"my message", "host/path", "1555", "555", "123456", "eyJ", "quoted"} {
			if strings.Contains(got, part) {
				t.Errorf("%q left %q", secret, got)
			}
		}
	}
	if got := clean("Failed to connect: i/o timeout"); got != "Failed to connect: i/o timeout" {
		t.Errorf("too much is gone: %q", got)
	}
	stack := cleanStack("goroutine 1 [running]:\nmain.run({0xc000, 0x5}, \"hi\")\n\t/Users/me/src/main.go:10 +0x1\n")
	if stack != "main.run main.go:10" {
		t.Errorf("stack: %q", stack)
	}
}
