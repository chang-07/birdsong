package helper

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"time"

	"go.mau.fi/util/dbutil"
	_ "go.mau.fi/util/dbutil/litestream" // registers the sqlite3-fk-wal driver

	"maunium.net/go/mautrix/id"
)

// The helper's own tables live in the same database as bridgev2's, so that an event and
// the bookkeeping around it commit together.
const schema = `
CREATE TABLE IF NOT EXISTS bs_outbox (
	seq     INTEGER PRIMARY KEY AUTOINCREMENT,
	event   TEXT NOT NULL,
	room    TEXT NOT NULL,
	payload TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS bs_room (
	id           TEXT PRIMARY KEY,
	kind         TEXT NOT NULL,
	hidden       INTEGER NOT NULL DEFAULT 0,
	deleted      INTEGER NOT NULL DEFAULT 0,
	name         TEXT NOT NULL DEFAULT '',
	avatar       TEXT NOT NULL DEFAULT '',
	muted_until  INTEGER NOT NULL DEFAULT 0,
	archived     INTEGER NOT NULL DEFAULT 0,
	read_ts      INTEGER NOT NULL DEFAULT 0,
	power_levels TEXT NOT NULL DEFAULT '',
	sent         TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS bs_member (
	room TEXT NOT NULL,
	user TEXT NOT NULL,
	PRIMARY KEY (room, user)
);
CREATE INDEX IF NOT EXISTS bs_member_user ON bs_member (user);
CREATE TABLE IF NOT EXISTS bs_profile (
	user   TEXT PRIMARY KEY,
	name   TEXT NOT NULL DEFAULT '',
	avatar TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS bs_message (
	id           TEXT PRIMARY KEY,
	room         TEXT NOT NULL,
	sender       TEXT NOT NULL,
	sender_name  TEXT NOT NULL DEFAULT '',
	ts           INTEGER NOT NULL,
	outbound     INTEGER NOT NULL,
	preview      TEXT NOT NULL DEFAULT '',
	files        INTEGER NOT NULL DEFAULT 0,
	delivered_at INTEGER NOT NULL DEFAULT 0,
	read_at      INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS bs_message_room ON bs_message (room, ts);
CREATE TABLE IF NOT EXISTS bs_reaction (
	id      TEXT PRIMARY KEY,
	message TEXT NOT NULL,
	sender  TEXT NOT NULL,
	emoji   TEXT NOT NULL,
	ts      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS bs_reaction_message ON bs_reaction (message);
CREATE TABLE IF NOT EXISTS bs_outgoing (
	id      TEXT PRIMARY KEY,
	room    TEXT NOT NULL,
	ts      INTEGER NOT NULL,
	payload TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS bs_media (
	id   TEXT PRIMARY KEY,
	path TEXT NOT NULL,
	name TEXT NOT NULL DEFAULT '',
	mime TEXT NOT NULL DEFAULT '',
	size INTEGER NOT NULL DEFAULT 0
);
`

type store struct {
	db *dbutil.Database
	// wake tells the writer that the outbox may have grown.
	wake func()
}

func openDatabase(path string, log dbutil.DatabaseLogger) (*dbutil.Database, error) {
	uri := (&dbURI{path}).String()
	return dbutil.NewFromConfig("birdsong-bridge", dbutil.Config{
		PoolConfig: dbutil.PoolConfig{
			Type:         "sqlite3-fk-wal",
			URI:          uri,
			MaxOpenConns: 5,
			MaxIdleConns: 2,
		},
	}, log)
}

func (s *store) txn(ctx context.Context, fn func(ctx context.Context) error) error {
	return s.db.DoTxn(ctx, nil, fn)
}

func isNoRows(err error) bool { return errors.Is(err, sql.ErrNoRows) }

// emit adds a durable event. Events about messages carry their chat, which the writer
// fills in when it sends them, so a long backlog stays small.
func (s *store) emit(ctx context.Context, event string, room id.RoomID, payload any) error {
	raw, err := json.Marshal(payload)
	if err != nil {
		return err
	}
	_, err = s.db.Exec(ctx, `INSERT INTO bs_outbox (event, room, payload) VALUES ($1, $2, $3)`, event, room, string(raw))
	if err != nil {
		return fmt.Errorf("failed to queue event: %w", err)
	}
	s.wake()
	return nil
}

type outboxRow struct {
	seq     int64
	event   string
	room    id.RoomID
	payload string
}

func (s *store) outboxAfter(ctx context.Context, seq int64, limit int) ([]outboxRow, error) {
	rows, err := s.db.Query(ctx, `SELECT seq, event, room, payload FROM bs_outbox WHERE seq > $1 ORDER BY seq LIMIT $2`, seq, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []outboxRow
	for rows.Next() {
		var r outboxRow
		if err = rows.Scan(&r.seq, &r.event, &r.room, &r.payload); err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

func (s *store) ack(ctx context.Context, seq int64) error {
	_, err := s.db.Exec(ctx, `DELETE FROM bs_outbox WHERE seq <= $1`, seq)
	return err
}

type roomRow struct {
	ID          id.RoomID
	Kind        string
	Hidden      bool
	Deleted     bool
	Name        string
	Avatar      string
	MutedUntil  int64
	Archived    bool
	ReadTS      int64
	PowerLevels string
	Sent        string
}

func (s *store) room(ctx context.Context, roomID id.RoomID) (*roomRow, error) {
	r := &roomRow{ID: roomID}
	err := s.db.QueryRow(ctx, `
		SELECT kind, hidden, deleted, name, avatar, muted_until, archived, read_ts, power_levels, sent
		FROM bs_room WHERE id=$1`, roomID,
	).Scan(&r.Kind, &r.Hidden, &r.Deleted, &r.Name, &r.Avatar, &r.MutedUntil, &r.Archived, &r.ReadTS, &r.PowerLevels, &r.Sent)
	if isNoRows(err) {
		return nil, nil
	} else if err != nil {
		return nil, err
	}
	return r, nil
}

func (s *store) putRoom(ctx context.Context, r *roomRow) error {
	_, err := s.db.Exec(ctx, `
		INSERT INTO bs_room (id, kind, hidden, deleted, name, avatar, muted_until, archived, read_ts, power_levels, sent)
		VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
		ON CONFLICT (id) DO UPDATE SET kind=excluded.kind, hidden=excluded.hidden, deleted=excluded.deleted,
			name=excluded.name, avatar=excluded.avatar, muted_until=excluded.muted_until, archived=excluded.archived,
			read_ts=excluded.read_ts, power_levels=excluded.power_levels, sent=excluded.sent`,
		r.ID, r.Kind, r.Hidden, r.Deleted, r.Name, r.Avatar, r.MutedUntil, r.Archived, r.ReadTS, r.PowerLevels, r.Sent)
	return err
}

// setRoom updates one column. The name comes from this package only.
func (s *store) setRoom(ctx context.Context, roomID id.RoomID, column string, value any) (changed bool, err error) {
	res, err := s.db.Exec(ctx, `UPDATE bs_room SET `+column+`=$2 WHERE id=$1 AND `+column+`<>$2`, roomID, value)
	if err != nil {
		return false, err
	}
	n, err := res.RowsAffected()
	return n > 0, err
}

func (s *store) visibleRooms(ctx context.Context) ([]id.RoomID, error) {
	return s.ids(ctx, `SELECT id FROM bs_room WHERE hidden=0`)
}

func (s *store) ids(ctx context.Context, query string, args ...any) ([]id.RoomID, error) {
	rows, err := s.db.Query(ctx, query, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []id.RoomID
	for rows.Next() {
		var roomID id.RoomID
		if err = rows.Scan(&roomID); err != nil {
			return nil, err
		}
		out = append(out, roomID)
	}
	return out, rows.Err()
}

func (s *store) addMember(ctx context.Context, roomID id.RoomID, user id.UserID) (bool, error) {
	res, err := s.db.Exec(ctx, `INSERT INTO bs_member (room, user) VALUES ($1, $2) ON CONFLICT DO NOTHING`, roomID, user)
	if err != nil {
		return false, err
	}
	n, err := res.RowsAffected()
	return n > 0, err
}

func (s *store) removeMember(ctx context.Context, roomID id.RoomID, user id.UserID) (bool, error) {
	res, err := s.db.Exec(ctx, `DELETE FROM bs_member WHERE room=$1 AND user=$2`, roomID, user)
	if err != nil {
		return false, err
	}
	n, err := res.RowsAffected()
	return n > 0, err
}

type profile struct {
	User   id.UserID
	Name   string
	Avatar string
}

// members lists up to limit people of a room with their profiles, oldest first.
func (s *store) members(ctx context.Context, roomID id.RoomID, limit int) ([]profile, error) {
	rows, err := s.db.Query(ctx, `
		SELECT m.user, COALESCE(p.name, ''), COALESCE(p.avatar, '')
		FROM bs_member m LEFT JOIN bs_profile p ON p.user=m.user
		WHERE m.room=$1 ORDER BY m.user<>$3, m.rowid LIMIT $2`, roomID, limit, myUserID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []profile
	for rows.Next() {
		var p profile
		if err = rows.Scan(&p.User, &p.Name, &p.Avatar); err != nil {
			return nil, err
		}
		out = append(out, p)
	}
	return out, rows.Err()
}

func (s *store) isMember(ctx context.Context, roomID id.RoomID, user id.UserID) (ok bool, err error) {
	err = s.db.QueryRow(ctx, `SELECT EXISTS(SELECT 1 FROM bs_member WHERE room=$1 AND user=$2)`, roomID, user).Scan(&ok)
	return
}

func (s *store) profile(ctx context.Context, user id.UserID) (p profile, err error) {
	p.User = user
	err = s.db.QueryRow(ctx, `SELECT name, avatar FROM bs_profile WHERE user=$1`, user).Scan(&p.Name, &p.Avatar)
	if isNoRows(err) {
		err = nil
	}
	return
}

func (s *store) setProfile(ctx context.Context, user id.UserID, column, value string) error {
	_, err := s.db.Exec(ctx, `INSERT INTO bs_profile (user, `+column+`) VALUES ($1, $2)
		ON CONFLICT (user) DO UPDATE SET `+column+`=excluded.`+column, user, value)
	return err
}

// roomsOf lists the rooms whose chat object shows this person.
func (s *store) roomsOf(ctx context.Context, user id.UserID) ([]id.RoomID, error) {
	return s.ids(ctx, `SELECT m.room FROM bs_member m JOIN bs_room r ON r.id=m.room WHERE m.user=$1 AND r.hidden=0`, user)
}

type messageRow struct {
	ID          id.EventID
	Room        id.RoomID
	Sender      id.UserID
	SenderName  string
	TS          int64
	Outbound    bool
	Preview     string
	Files       int
	DeliveredAt int64
	ReadAt      int64
}

const messageColumns = `id, room, sender, sender_name, ts, outbound, preview, files, delivered_at, read_at`

func scanMessage(row dbutil.Scannable) (*messageRow, error) {
	var m messageRow
	err := row.Scan(&m.ID, &m.Room, &m.Sender, &m.SenderName, &m.TS, &m.Outbound, &m.Preview, &m.Files, &m.DeliveredAt, &m.ReadAt)
	if isNoRows(err) {
		return nil, nil
	} else if err != nil {
		return nil, err
	}
	return &m, nil
}

func (s *store) message(ctx context.Context, eventID id.EventID) (*messageRow, error) {
	return scanMessage(s.db.QueryRow(ctx, `SELECT `+messageColumns+` FROM bs_message WHERE id=$1`, eventID))
}

func (s *store) putMessage(ctx context.Context, m *messageRow) error {
	_, err := s.db.Exec(ctx, `
		INSERT INTO bs_message (`+messageColumns+`) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
		ON CONFLICT (id) DO UPDATE SET preview=excluded.preview, files=excluded.files, sender_name=excluded.sender_name, ts=excluded.ts`,
		m.ID, m.Room, m.Sender, m.SenderName, m.TS, m.Outbound, m.Preview, m.Files, m.DeliveredAt, m.ReadAt)
	return err
}

func (s *store) deleteMessage(ctx context.Context, eventID id.EventID) error {
	if _, err := s.db.Exec(ctx, `DELETE FROM bs_reaction WHERE message=$1`, eventID); err != nil {
		return err
	}
	_, err := s.db.Exec(ctx, `DELETE FROM bs_message WHERE id=$1`, eventID)
	return err
}

func (s *store) hasMessages(ctx context.Context, roomID id.RoomID) (ok bool, err error) {
	err = s.db.QueryRow(ctx, `SELECT EXISTS(SELECT 1 FROM bs_message WHERE room=$1)`, roomID).Scan(&ok)
	return
}

// unreadByOthers lists my newest messages up to a time that nobody has read yet.
func (s *store) unreadByOthers(ctx context.Context, roomID id.RoomID, ts int64, limit int) ([]*messageRow, error) {
	rows, err := s.db.Query(ctx, `SELECT `+messageColumns+` FROM (
			SELECT `+messageColumns+` FROM bs_message
			WHERE room=$1 AND outbound=1 AND read_at=0 AND ts<=$2 ORDER BY ts DESC LIMIT $3
		) ORDER BY ts`, roomID, ts, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*messageRow
	for rows.Next() {
		m, err := scanMessage(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, m)
	}
	return out, rows.Err()
}

// markAllRead closes the messages that unreadByOthers left out because of its limit.
func (s *store) markAllRead(ctx context.Context, roomID id.RoomID, ts, readAt int64) error {
	_, err := s.db.Exec(ctx, `UPDATE bs_message SET read_at=$3 WHERE room=$1 AND outbound=1 AND read_at=0 AND ts<=$2`, roomID, ts, readAt)
	return err
}

func (s *store) setReceipt(ctx context.Context, eventID id.EventID, deliveredAt, readAt int64) error {
	_, err := s.db.Exec(ctx, `UPDATE bs_message SET delivered_at=$2, read_at=$3 WHERE id=$1`, eventID, deliveredAt, readAt)
	return err
}

type reactionRow struct {
	ID      id.EventID
	Message id.EventID
	Sender  id.UserID
	Emoji   string
}

func (s *store) putReaction(ctx context.Context, r *reactionRow) error {
	_, err := s.db.Exec(ctx, `
		INSERT INTO bs_reaction (id, message, sender, emoji, ts) VALUES ($1, $2, $3, $4, $5)
		ON CONFLICT (id) DO UPDATE SET emoji=excluded.emoji`,
		r.ID, r.Message, r.Sender, r.Emoji, time.Now().UnixMilli())
	return err
}

func (s *store) reaction(ctx context.Context, eventID id.EventID) (*reactionRow, error) {
	r := reactionRow{ID: eventID}
	err := s.db.QueryRow(ctx, `SELECT message, sender, emoji FROM bs_reaction WHERE id=$1`, eventID).Scan(&r.Message, &r.Sender, &r.Emoji)
	if isNoRows(err) {
		return nil, nil
	} else if err != nil {
		return nil, err
	}
	return &r, nil
}

func (s *store) deleteReaction(ctx context.Context, r *reactionRow) error {
	_, err := s.db.Exec(ctx, `DELETE FROM bs_reaction WHERE message=$1 AND sender=$2 AND emoji=$3`, r.Message, r.Sender, r.Emoji)
	return err
}

// reactions is the full list for one message: one entry for each person and emoji.
func (s *store) reactions(ctx context.Context, eventID id.EventID) ([]reactionRow, error) {
	rows, err := s.db.Query(ctx, `
		SELECT MIN(id), sender, emoji FROM bs_reaction WHERE message=$1
		GROUP BY sender, emoji ORDER BY MIN(ts), MIN(rowid)`, eventID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []reactionRow
	for rows.Next() {
		r := reactionRow{Message: eventID}
		if err = rows.Scan(&r.ID, &r.Sender, &r.Emoji); err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

type outgoingRow struct {
	ID      id.EventID
	Room    id.RoomID
	TS      int64
	Message *message
}

func (s *store) putOutgoing(ctx context.Context, eventID id.EventID, roomID id.RoomID, msg *message) error {
	raw, err := json.Marshal(msg)
	if err != nil {
		return err
	}
	_, err = s.db.Exec(ctx, `INSERT INTO bs_outgoing (id, room, ts, payload) VALUES ($1, $2, $3, $4)`, eventID, roomID, msg.SentAt, string(raw))
	return err
}

func (s *store) scanOutgoing(row dbutil.Scannable) (*outgoingRow, error) {
	var r outgoingRow
	var raw string
	err := row.Scan(&r.ID, &r.Room, &r.TS, &raw)
	if isNoRows(err) {
		return nil, nil
	} else if err != nil {
		return nil, err
	}
	r.Message = &message{}
	return &r, json.Unmarshal([]byte(raw), r.Message)
}

func (s *store) outgoing(ctx context.Context, eventID id.EventID) (*outgoingRow, error) {
	return s.scanOutgoing(s.db.QueryRow(ctx, `SELECT id, room, ts, payload FROM bs_outgoing WHERE id=$1`, eventID))
}

func (s *store) allOutgoing(ctx context.Context) ([]*outgoingRow, error) {
	rows, err := s.db.Query(ctx, `SELECT id, room, ts, payload FROM bs_outgoing ORDER BY ts`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*outgoingRow
	for rows.Next() {
		r, err := s.scanOutgoing(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

func (s *store) deleteOutgoing(ctx context.Context, eventID id.EventID) error {
	_, err := s.db.Exec(ctx, `DELETE FROM bs_outgoing WHERE id=$1`, eventID)
	return err
}

type mediaRow struct {
	ID   string
	Path string
	Name string
	Mime string
	Size int64
}

func (s *store) media(ctx context.Context, mediaID string) (*mediaRow, error) {
	m := mediaRow{ID: mediaID}
	err := s.db.QueryRow(ctx, `SELECT path, name, mime, size FROM bs_media WHERE id=$1`, mediaID).Scan(&m.Path, &m.Name, &m.Mime, &m.Size)
	if isNoRows(err) {
		return nil, nil
	} else if err != nil {
		return nil, err
	}
	return &m, nil
}

func (s *store) putMedia(ctx context.Context, m *mediaRow) error {
	_, err := s.db.Exec(ctx, `INSERT INTO bs_media (id, path, name, mime, size) VALUES ($1, $2, $3, $4, $5)
		ON CONFLICT (id) DO UPDATE SET path=excluded.path, size=excluded.size`, m.ID, m.Path, m.Name, m.Mime, m.Size)
	return err
}
