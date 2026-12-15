package helper

import (
	"bytes"
	"context"
	"crypto/sha256"
	"errors"
	"fmt"
	"io"
	"mime"
	"net/http"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"sync"
	"time"

	"maunium.net/go/mautrix/bridgev2"
	"maunium.net/go/mautrix/event"
	"maunium.net/go/mautrix/id"
	"maunium.net/go/mautrix/mediaproxy"
)

// maxFileSize is the largest file that connectors should copy.
const maxFileSize = 2 << 30

// mediaStore keeps files in <dir>/media under names made from their content.
type mediaStore struct {
	dir   string
	store *store

	lock     sync.Mutex
	inFlight map[string]*download
}

type download struct {
	done chan struct{}
	row  *mediaRow
	err  error
}

func newMediaStore(dir string, s *store) (*mediaStore, error) {
	m := &mediaStore{dir: filepath.Join(dir, "media"), store: s, inFlight: make(map[string]*download)}
	if err := privateDir(m.dir); err != nil {
		return nil, err
	}
	// Temporary files of a helper that stopped half way.
	stale, _ := filepath.Glob(filepath.Join(m.dir, ".tmp-*"))
	for _, path := range stale {
		_ = os.Remove(path)
	}
	return m, nil
}

func (m *mediaStore) path(row *mediaRow) string { return filepath.Join(m.dir, row.Path) }

var safeExtension = regexp.MustCompile(`^\.[A-Za-z0-9]{1,8}$`)

func extension(name, mimeType string) string {
	if ext := filepath.Ext(name); safeExtension.MatchString(ext) {
		return strings.ToLower(ext)
	}
	switch base, _, _ := strings.Cut(mimeType, ";"); base {
	case "image/jpeg":
		return ".jpg"
	case "image/png":
		return ".png"
	case "image/webp":
		return ".webp"
	case "image/gif":
		return ".gif"
	case "video/mp4":
		return ".mp4"
	case "audio/ogg":
		return ".ogg"
	case "audio/mp4":
		return ".m4a"
	case "", "application/octet-stream":
	default:
		if exts, _ := mime.ExtensionsByType(base); len(exts) > 0 {
			return exts[0]
		}
	}
	return ""
}

func (m *mediaStore) temp() (*os.File, error) { return os.CreateTemp(m.dir, ".tmp-*") }

func discard(f *os.File) {
	_ = f.Close()
	_ = os.Remove(f.Name())
}

// keep moves a finished temporary file into the store. An empty mediaID means the id is
// made from the content.
func (m *mediaStore) keep(ctx context.Context, f *os.File, mediaID, name, mimeType string) (*mediaRow, error) {
	if _, err := f.Seek(0, io.SeekStart); err != nil {
		return nil, err
	}
	hash := sha256.New()
	size, err := io.Copy(hash, f)
	if err != nil {
		return nil, err
	}
	if mimeType == "" || mimeType == "application/octet-stream" {
		head := make([]byte, 512)
		n, _ := f.ReadAt(head, 0)
		mimeType = http.DetectContentType(head[:n])
	}
	sum := hash.Sum(nil)
	if mediaID == "" {
		mediaID = localMediaID(sum)
		if old, err := m.store.media(ctx, mediaID); err != nil {
			return nil, err
		} else if old != nil {
			if _, err = os.Stat(m.path(old)); err == nil {
				return old, nil
			}
		}
	}
	row := &mediaRow{
		ID: mediaID, Path: fmt.Sprintf("%x%s", sum, extension(name, mimeType)), Name: name, Mime: mimeType, Size: size,
	}
	if err = f.Chmod(0o600); err != nil {
		return nil, err
	}
	if err = os.Rename(f.Name(), m.path(row)); err != nil {
		return nil, err
	}
	return row, m.store.putMedia(ctx, row)
}

func (m *mediaStore) add(ctx context.Context, data io.Reader, name, mimeType string) (*mediaRow, error) {
	f, err := m.temp()
	if err != nil {
		return nil, err
	}
	defer discard(f)
	if _, err = io.Copy(f, data); err != nil {
		return nil, err
	}
	return m.keep(ctx, f, "", name, mimeType)
}

// stream is the file-based upload that connectors use for large or converted media.
func (m *mediaStore) stream(ctx context.Context, cb bridgev2.FileStreamCallback) (*mediaRow, error) {
	f, err := m.temp()
	if err != nil {
		return nil, err
	}
	defer discard(f)
	res, err := cb(f)
	if err != nil {
		return nil, bridgev2.CallbackError{Type: "write", Wrapped: err}
	}
	if res.ReplacementFile != "" {
		defer os.Remove(res.ReplacementFile)
		replacement, err := os.Open(res.ReplacementFile)
		if err != nil {
			return nil, err
		}
		defer replacement.Close()
		return m.add(ctx, replacement, res.FileName, res.MimeType)
	}
	return m.keep(ctx, f, "", res.FileName, res.MimeType)
}

var errMediaNotFound = errors.New("the file is not available any more")

// kept finds a file that is already on the disk, or nil.
func (m *mediaStore) kept(ctx context.Context, mediaID string) (*mediaRow, error) {
	row, err := m.store.media(ctx, mediaID)
	if err != nil || row == nil {
		return nil, err
	}
	if _, err = os.Stat(m.path(row)); err != nil {
		return nil, nil
	}
	return row, nil
}

// fetch returns a stored file and downloads it first if necessary. Callers that ask for
// the same file share one download.
func (m *mediaStore) fetch(ctx context.Context, net bridgev2.NetworkConnector, mediaID string) (*mediaRow, error) {
	if row, err := m.kept(ctx, mediaID); row != nil || err != nil {
		return row, err
	}
	networkID, ok := parseNetworkMediaID(mediaID)
	direct, can := net.(bridgev2.DirectMediableNetwork)
	if !ok || !can {
		return nil, errMediaNotFound
	}

	m.lock.Lock()
	d, running := m.inFlight[mediaID]
	if !running {
		d = &download{done: make(chan struct{})}
		m.inFlight[mediaID] = d
		go func() {
			ctx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 10*time.Minute)
			defer cancel()
			defer func() {
				if p := recover(); p != nil {
					d.err = fmt.Errorf("download failed")
				}
				m.lock.Lock()
				delete(m.inFlight, mediaID)
				m.lock.Unlock()
				close(d.done)
			}()
			// Another download may have ended since the look above.
			if d.row, d.err = m.kept(ctx, mediaID); d.row != nil || d.err != nil {
				return
			}
			d.row, d.err = m.download(ctx, func() (mediaproxy.GetMediaResponse, error) {
				return direct.Download(ctx, networkID, nil)
			}, mediaID)
		}()
	}
	m.lock.Unlock()
	select {
	case <-d.done:
		return d.row, d.err
	case <-ctx.Done():
		return nil, ctx.Err()
	}
}

func (m *mediaStore) download(
	ctx context.Context, get func() (mediaproxy.GetMediaResponse, error), mediaID string,
) (*mediaRow, error) {
	res, err := get()
	if err != nil {
		return nil, err
	}
	f, err := m.temp()
	if err != nil {
		return nil, err
	}
	defer discard(f)
	switch res := res.(type) {
	case *mediaproxy.GetMediaResponseURL:
		req, err := http.NewRequestWithContext(ctx, http.MethodGet, res.URL, nil)
		if err != nil {
			return nil, err
		}
		resp, err := http.DefaultClient.Do(req)
		if err != nil {
			return nil, err
		}
		defer resp.Body.Close()
		if resp.StatusCode == http.StatusNotFound || resp.StatusCode == http.StatusGone || resp.StatusCode == http.StatusForbidden {
			return nil, errMediaNotFound
		} else if resp.StatusCode != http.StatusOK {
			return nil, fmt.Errorf("unexpected status %d", resp.StatusCode)
		}
		if _, err = io.Copy(f, resp.Body); err != nil {
			return nil, err
		}
		return m.keep(ctx, f, mediaID, "", resp.Header.Get("Content-Type"))
	case *mediaproxy.GetMediaResponseFile:
		meta, err := res.Callback(f)
		if err != nil {
			return nil, err
		}
		mimeType := ""
		if meta != nil {
			mimeType = meta.ContentType
			if meta.ReplacementFile != "" {
				defer os.Remove(meta.ReplacementFile)
				replacement, err := os.Open(meta.ReplacementFile)
				if err != nil {
					return nil, err
				}
				defer replacement.Close()
				if err = f.Truncate(0); err != nil {
					return nil, err
				} else if _, err = f.Seek(0, io.SeekStart); err != nil {
					return nil, err
				} else if _, err = io.Copy(f, replacement); err != nil {
					return nil, err
				}
			}
		}
		return m.keep(ctx, f, mediaID, "", mimeType)
	case mediaproxy.GetMediaResponseWriter:
		if data, ok := res.(*mediaproxy.GetMediaResponseData); ok {
			defer data.Reader.Close()
		}
		if _, err = res.WriteTo(f); err != nil {
			return nil, err
		}
		return m.keep(ctx, f, mediaID, "", res.GetContentType())
	default:
		return nil, fmt.Errorf("unexpected media response %T", res)
	}
}

// open gives connectors the content behind a URI.
func (h *Helper) openMedia(ctx context.Context, uri id.ContentURIString, enc *event.EncryptedFileInfo) (string, error) {
	if enc != nil {
		return "", errors.New("encrypted files are not used here")
	}
	row, err := h.media.fetch(ctx, h.bridge.Network, mediaID(uri))
	if err != nil {
		return "", err
	}
	return h.media.path(row), nil
}

// UploadMedia implements bridgev2.MatrixAPI.
func (a *intent) UploadMedia(
	ctx context.Context, _ id.RoomID, data []byte, fileName, mimeType string,
) (id.ContentURIString, *event.EncryptedFileInfo, error) {
	row, err := a.h.media.add(ctx, bytes.NewReader(data), fileName, mimeType)
	if err != nil {
		return "", nil, err
	}
	return id.ContentURIString(mxcPrefix + row.ID), nil, nil
}

// UploadMediaStream implements bridgev2.MatrixAPI.
func (a *intent) UploadMediaStream(
	ctx context.Context, _ id.RoomID, _ int64, _ bool, cb bridgev2.FileStreamCallback,
) (id.ContentURIString, *event.EncryptedFileInfo, error) {
	row, err := a.h.media.stream(ctx, cb)
	if err != nil {
		return "", nil, err
	}
	return id.ContentURIString(mxcPrefix + row.ID), nil, nil
}

// DownloadMedia implements bridgev2.MatrixAPI.
func (a *intent) DownloadMedia(ctx context.Context, uri id.ContentURIString, file *event.EncryptedFileInfo) ([]byte, error) {
	path, err := a.h.openMedia(ctx, uri, file)
	if err != nil {
		return nil, err
	}
	return os.ReadFile(path)
}

// DownloadMediaToFile implements bridgev2.MatrixAPI.
func (a *intent) DownloadMediaToFile(
	ctx context.Context, uri id.ContentURIString, file *event.EncryptedFileInfo, writable bool, callback func(*os.File) error,
) error {
	path, err := a.h.openMedia(ctx, uri, file)
	if err != nil {
		return err
	}
	stored, err := os.Open(path)
	if err != nil {
		return err
	}
	defer stored.Close()
	if !writable {
		return callback(stored)
	}
	// The connector may change the file, so it gets a copy.
	scratch, err := a.h.media.temp()
	if err != nil {
		return err
	}
	defer discard(scratch)
	if _, err = io.Copy(scratch, stored); err != nil {
		return err
	} else if _, err = scratch.Seek(0, io.SeekStart); err != nil {
		return err
	}
	return callback(scratch)
}
