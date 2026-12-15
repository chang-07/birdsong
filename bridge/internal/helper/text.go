package helper

import (
	"context"
	"encoding/json/v2"
	"regexp"
	"strings"
	"unicode/utf8"

	"maunium.net/go/mautrix/event"
	"maunium.net/go/mautrix/format"
	"maunium.net/go/mautrix/id"
)

// A heading is a paragraph here: the app shows plain text.
var headingTag = regexp.MustCompile(`(?i)<(/?)h[1-6](\s[^>]*)?>`)

func keep(s string, _ format.Context) string { return s }

var htmlParser = &format.HTMLParser{
	TabsToSpaces:           4,
	Newline:                "\n",
	HorizontalLine:         "\n---\n",
	BoldConverter:          keep,
	ItalicConverter:        keep,
	UnderlineConverter:     keep,
	StrikethroughConverter: keep,
	MonospaceConverter:     keep,
	MathConverter:          keep,
	MonospaceBlockConverter: func(code, _ string, _ format.Context) string {
		return strings.TrimSuffix(code, "\n")
	},
	SpoilerConverter: func(text, _ string, _ format.Context) string { return text },
	PillConverter: func(name, target, _ string, _ format.Context) string {
		if strings.HasPrefix(target, "@") && !strings.HasPrefix(name, "@") {
			return "@" + name
		}
		return name
	},
	LinkConverter: func(text, href string, _ format.Context) string {
		bare := strings.TrimSuffix(href, "/")
		for _, prefix := range []string{"", "mailto:", "tel:", "http://", "https://"} {
			if strings.TrimSuffix(text, "/") == strings.TrimPrefix(bare, prefix) {
				return text
			}
		}
		if strings.TrimSpace(text) == "" {
			return href
		}
		return text + " (" + href + ")"
	},
	ImageConverter: func(_, alt, title, _, _ string, _ bool) string {
		if alt != "" {
			return alt
		}
		return title
	},
}

// plainText is the text of a message without its markup.
func plainText(content *event.MessageEventContent) string {
	text := content.Body
	if content.Format == event.FormatHTML && content.FormattedBody != "" {
		html := headingTag.ReplaceAllString(content.FormattedBody, "<${1}p>")
		if parsed := htmlParser.Parse(html, format.NewContext(context.Background())); parsed != "" {
			text = parsed
		}
	}
	return strings.TrimSpace(strings.ReplaceAll(text, " ", " "))
}

// convertContent splits a Matrix message into protocol text and files.
func convertContent(content *event.MessageEventContent, sticker bool) (text string, files []file) {
	files = []file{}
	switch content.MsgType {
	case event.MsgLocation:
		text = content.Body
		if at := strings.TrimPrefix(content.GeoURI, "geo:"); at != "" {
			at, _, _ = strings.Cut(at, ";")
			link := "https://maps.apple.com/?ll=" + at
			if !strings.Contains(text, link) {
				text = strings.TrimSpace(text + "\n" + link)
			}
		}
		return text, files
	case event.MsgImage, event.MsgVideo, event.MsgAudio, event.MsgFile, event.CapMsgSticker:
	default:
		if content.URL == "" && content.File == nil && !sticker {
			text = plainText(content)
			for _, item := range content.GalleryItems {
				_, more := convertContent(item, false)
				files = append(files, more...)
			}
			return text, files
		}
	}
	uri := content.URL
	if uri == "" && content.File != nil {
		uri = content.File.URL
	}
	name := content.FileName
	if name == "" {
		name = content.Body
	}
	f := file{Media: mediaID(uri), Name: name}
	if content.Info != nil {
		f.Mime = content.Info.MimeType
		f.Size = int64(content.Info.Size)
	}
	if f.Mime == "" {
		switch {
		case content.MsgType == event.MsgImage, sticker:
			f.Mime = "image/png"
		case content.MsgType == event.MsgVideo:
			f.Mime = "video/mp4"
		case content.MsgType == event.MsgAudio:
			f.Mime = "audio/ogg"
		}
	}
	if f.Media == "" {
		// The connector could not get the file. Its text says why.
		return plainText(content), files
	}
	files = append(files, f)
	if !sticker && content.FileName != "" && content.Body != content.FileName {
		text = plainText(content)
	}
	return text, files
}

const previewLength = 280

// preview is what a reply to this message quotes.
func preview(text string, files []file) string {
	if text == "" && len(files) > 0 {
		text = files[0].Name
	}
	if utf8.RuneCountInString(text) <= previewLength {
		return text
	}
	return strings.TrimSpace(string([]rune(text)[:previewLength])) + "…"
}

// clientContent re-reads content the way a Matrix client's event arrives, so that
// connectors see the parsed and the raw form.
func clientContent(evtType event.Type, parsed any) (event.Content, error) {
	raw, err := json.Marshal(&event.Content{Parsed: parsed})
	if err != nil {
		return event.Content{}, err
	}
	var content event.Content
	if err = json.Unmarshal(raw, &content); err != nil {
		return event.Content{}, err
	}
	return content, content.ParseRaw(evtType)
}

func replyTarget(rel *event.RelatesTo) id.EventID {
	if target := rel.GetNonFallbackReplyTo(); target != "" {
		return target
	}
	return rel.GetThreadParent()
}
