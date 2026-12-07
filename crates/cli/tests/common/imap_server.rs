use super::*;

fn mail_flags(uid: i64) -> &'static str {
    if uid == 11 { "" } else { "\\Seen" }
}

#[derive(Clone)]
pub struct FakeMail {
    pub uid: i64,
    pub flags: String,
    pub source: Vec<u8>,
}

#[derive(Default)]
pub struct ImapStats {
    pub commands: Mutex<Vec<String>>,
    pub bytes: AtomicUsize,
    pub connections: AtomicUsize,
}

impl ImapStats {
    pub fn commands(&self) -> Vec<String> {
        self.commands.lock().unwrap().clone()
    }
    pub fn count(&self, prefix: &str) -> usize {
        self.commands().iter().filter(|c| c.to_ascii_uppercase().starts_with(prefix)).count()
    }
    pub fn bytes(&self) -> usize {
        self.bytes.load(Ordering::SeqCst)
    }
    pub fn reset(&self) {
        self.commands.lock().unwrap().clear();
        self.bytes.store(0, Ordering::SeqCst);
        self.connections.store(0, Ordering::SeqCst);
    }
}

pub type Mailboxes = Arc<dyn Fn(&str) -> Vec<FakeMail> + Send + Sync>;

fn fixture_mailboxes() -> Mailboxes {
    Arc::new(|user: &str| {
        if user == "me@old.example" {
            return vec![];
        }
        (10..=12).map(|uid| FakeMail { uid, flags: mail_flags(uid).into(), source: mail_source(uid) }).collect()
    })
}

pub fn spawn_imap() -> u16 {
    spawn_imap_with(fixture_mailboxes(), Duration::ZERO).0
}

pub fn spawn_imap_with(boxes: Mailboxes, delay: Duration) -> (u16, Arc<ImapStats>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let stats = Arc::new(ImapStats::default());
    let st = stats.clone();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (boxes, st) = (boxes.clone(), st.clone());
            st.connections.fetch_add(1, Ordering::SeqCst);
            thread::spawn(move || serve_imap(stream, boxes, st, delay));
        }
    });
    (port, stats)
}

fn split_header(src: &[u8]) -> (&[u8], &[u8]) {
    match src.windows(4).position(|w| w == b"\r\n\r\n") {
        Some(i) => (&src[..i + 4], &src[i + 4..]),
        None => (src, &[]),
    }
}

fn header_value(src: &[u8], name: &str) -> Option<String> {
    let (head, _) = split_header(src);
    String::from_utf8_lossy(head).lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_string())
    })
}

fn header_fields(src: &[u8], names: &[String]) -> Vec<u8> {
    let (head, _) = split_header(src);
    let text = String::from_utf8_lossy(head).into_owned();
    let mut out = String::new();
    let mut keep = false;
    for line in text.split("\r\n") {
        if line.is_empty() {
            continue;
        }
        if !line.starts_with([' ', '\t']) {
            keep = line.split_once(':').is_some_and(|(k, _)| names.iter().any(|n| n.eq_ignore_ascii_case(k.trim())));
        }
        if keep {
            out.push_str(line);
            out.push_str("\r\n");
        }
    }
    out.push_str("\r\n");
    out.into_bytes()
}

fn in_set(set: &str, n: i64, max: i64) -> bool {
    set.split(',').any(|part| {
        let v = |s: &str| if s == "*" { max } else { s.parse().unwrap_or(-1) };
        match part.split_once(':') {
            Some((a, b)) => {
                let (a, b) = (v(a), v(b));
                n >= a.min(b) && n <= a.max(b)
            }
            None => n == v(part),
        }
    })
}

fn fetch_items(items: &str) -> Vec<String> {
    let inner = items.trim();
    let inner = inner.strip_prefix('(').unwrap_or(inner);
    let inner = inner.strip_suffix(')').unwrap_or(inner);
    let mut out = vec![];
    let mut cur = String::new();
    let mut depth = 0;
    for c in inner.chars() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => depth -= 1,
            ' ' if depth == 0 => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn fetch_reply(seq: usize, m: &FakeMail, items: &[String]) -> Vec<u8> {
    let mut out = format!("* {seq} FETCH (UID {}", m.uid).into_bytes();
    for item in items {
        let up = item.to_ascii_uppercase();
        match up.as_str() {
            "UID" => continue,
            "FLAGS" => {
                out.extend_from_slice(format!(" FLAGS ({})", m.flags).as_bytes());
                continue;
            }
            "RFC822.SIZE" => {
                out.extend_from_slice(format!(" RFC822.SIZE {}", m.source.len()).as_bytes());
                continue;
            }
            _ => {}
        }
        let Some(rest) = up.strip_prefix("BODY.PEEK[").or_else(|| up.strip_prefix("BODY[")) else { continue };
        let close = rest.find(']').unwrap();
        let section = &rest[..close];
        let partial = &rest[close + 1..];
        let mut data: Vec<u8> = if section.is_empty() {
            m.source.clone()
        } else if section == "HEADER" {
            split_header(&m.source).0.to_vec()
        } else if section == "TEXT" {
            split_header(&m.source).1.to_vec()
        } else if let Some(f) = section.strip_prefix("HEADER.FIELDS (") {
            let names: Vec<String> = f.trim_end_matches(')').split_whitespace().map(str::to_string).collect();
            header_fields(&m.source, &names)
        } else {
            vec![]
        };
        let mut origin = String::new();
        if let Some(range) = partial.strip_prefix('<').and_then(|p| p.strip_suffix('>')) {
            let (a, b) = range.split_once('.').unwrap();
            let (a, b): (usize, usize) = (a.parse().unwrap(), b.parse().unwrap());
            data = data.get(a.min(data.len())..(a + b).min(data.len())).unwrap_or_default().to_vec();
            origin = format!("<{a}>");
        }
        let original = &item[item.find('[').unwrap()..];
        let name = &original[..original.find(']').unwrap() + 1];
        out.extend_from_slice(format!(" BODY{name}{origin} {{{}}}\r\n", data.len()).as_bytes());
        out.extend_from_slice(&data);
    }
    out.extend_from_slice(b")\r\n");
    out
}

fn serve_imap(stream: TcpStream, boxes: Mailboxes, stats: Arc<ImapStats>, delay: Duration) {
    let mut out = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    let send = |out: &mut TcpStream, data: &[u8]| {
        stats.bytes.fetch_add(data.len(), Ordering::SeqCst);
        let _ = out.write_all(data);
    };
    send(&mut out, b"* OK fake IMAP ready\r\n");
    let mut msgs: Vec<FakeMail> = vec![];
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let line = line.trim_end().to_string();
        let (tag, cmd) = line.split_once(' ').unwrap_or((&line, ""));
        let upper = cmd.to_ascii_uppercase();
        stats.commands.lock().unwrap().push(cmd.to_string());
        if !delay.is_zero() {
            thread::sleep(delay);
        }
        if ["STORE", "UID STORE", "APPEND", "COPY", "UID COPY", "MOVE", "UID MOVE", "EXPUNGE"].iter().any(|w| upper.starts_with(w)) {
            WRITES.fetch_add(1, Ordering::SeqCst);
        }
        if upper.starts_with("LOGIN") {
            let user = cmd.split('"').nth(1).unwrap_or("").to_string();
            msgs = boxes(&user);
            send(&mut out, format!("{tag} OK logged in\r\n").as_bytes());
        } else if upper.starts_with("SELECT") {
            send(&mut out, format!("* {} EXISTS\r\n* OK [UIDVALIDITY 7] ok\r\n{tag} OK [READ-WRITE] selected\r\n", msgs.len()).as_bytes());
        } else if let Some(criteria) = upper.strip_prefix("UID SEARCH ") {
            let found: Vec<i64> = if let Some(q) = criteria.strip_prefix("HEADER MESSAGE-ID ") {
                let want = cmd[cmd.len() - q.len()..].trim_matches('"').to_string();
                msgs.iter().filter(|m| header_value(&m.source, "message-id").is_some_and(|v| v.eq_ignore_ascii_case(&want))).map(|m| m.uid).collect()
            } else if criteria.trim() == "UNSEEN" {
                msgs.iter().filter(|m| !m.flags.contains("\\Seen")).map(|m| m.uid).collect()
            } else {
                msgs.iter().map(|m| m.uid).collect()
            };
            let list: String = found.iter().map(|u| format!(" {u}")).collect();
            send(&mut out, format!("* SEARCH{list}\r\n{tag} OK done\r\n").as_bytes());
        } else if upper.starts_with("UID FETCH ") || upper.starts_with("FETCH ") {
            let by_uid = upper.starts_with("UID ");
            let rest = if by_uid { &cmd[10..] } else { &cmd[6..] };
            let (set, items) = rest.split_once(' ').unwrap_or((rest, "(UID)"));
            let items = fetch_items(items);
            let max_uid = msgs.iter().map(|m| m.uid).max().unwrap_or(0);
            let max_seq = msgs.len() as i64;
            let mut reply = vec![];
            for (i, m) in msgs.iter().enumerate() {
                let hit = if by_uid { in_set(set, m.uid, max_uid) } else { in_set(set, i as i64 + 1, max_seq) };
                if hit {
                    reply.extend(fetch_reply(i + 1, m, &items));
                }
            }
            reply.extend_from_slice(format!("{tag} OK fetched\r\n").as_bytes());
            send(&mut out, &reply);
        } else if upper.starts_with("LOGOUT") {
            send(&mut out, format!("* BYE\r\n{tag} OK bye\r\n").as_bytes());
            return;
        } else {
            send(&mut out, format!("{tag} BAD unknown\r\n").as_bytes());
        }
    }
}

