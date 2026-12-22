//! A minimal read-only SQLite reader, enough to read a browser's cookie table: the file header, table b-trees
//! (interior and leaf pages), overflow pages, records, `sqlite_schema` and the committed frames of a `-wal` file.
//! Indexes, `WITHOUT ROWID` tables and UTF-16 databases are not read.
//!
//! File format: https://www.sqlite.org/fileformat2.html

use std::collections::HashMap;
use std::path::Path;

/// One column value.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Int(i64),
    Real(f64),
    Text(Vec<u8>),
    Blob(Vec<u8>),
}

impl Value {
    /// Text or blob bytes; empty for anything else.
    pub fn bytes(&self) -> &[u8] {
        match self {
            Value::Text(b) | Value::Blob(b) => b,
            _ => &[],
        }
    }

    pub fn text(&self) -> String {
        match self {
            Value::Int(i) => i.to_string(),
            Value::Real(f) => f.to_string(),
            _ => String::from_utf8_lossy(self.bytes()).into_owned(),
        }
    }

    pub fn int(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            Value::Real(f) => Some(*f as i64),
            Value::Text(t) => std::str::from_utf8(t).ok()?.trim().parse().ok(),
            _ => None,
        }
    }
}

/// A table read whole: its column names (from the `CREATE TABLE` statement) and every row.
#[derive(Debug, Clone)]
pub struct Table {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

impl Table {
    /// The index of column `name` (ASCII case-insensitive, as SQLite matches names).
    pub fn col(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.eq_ignore_ascii_case(name))
    }
}

pub struct Db {
    main: Vec<u8>,
    page_size: usize,
    usable: usize,
    /// Pages whose latest committed copy is in the WAL: page number -> offset of the page data in `wal`.
    wal_pages: HashMap<u32, usize>,
    wal: Vec<u8>,
}

type R<T> = Result<T, String>;

impl Db {
    /// Reads `path` and, when present, `path-wal` into memory. The WAL is read first: a checkpoint that runs between
    /// the two reads then only leaves the main file newer than the WAL frames, which hold the same or older pages.
    pub fn open_path(path: &Path) -> std::io::Result<Db> {
        let mut wal_path = path.as_os_str().to_owned();
        wal_path.push("-wal");
        let wal = std::fs::read(&wal_path).ok();
        let main = std::fs::read(path)?;
        Db::open(main, wal).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    pub fn open(main: Vec<u8>, wal: Option<Vec<u8>>) -> R<Db> {
        let wal = wal.unwrap_or_default();
        let wal_page_size = wal_page_size(&wal);
        let page_size = if main.len() >= 100 {
            if &main[..16] != b"SQLite format 3\0" {
                return Err("not an SQLite database".into());
            }
            match u16::from_be_bytes([main[16], main[17]]) {
                1 => 65536,
                n => n as usize,
            }
        } else if main.is_empty() {
            // A database whose every page is still in the WAL.
            wal_page_size.ok_or("empty database")?
        } else {
            return Err("not an SQLite database (too short)".into());
        };
        if !(512..=65536).contains(&page_size) || !page_size.is_power_of_two() {
            return Err(format!("bad page size {page_size}"));
        }
        let mut db = Db { main, page_size, usable: page_size, wal_pages: HashMap::new(), wal };
        if wal_page_size == Some(page_size) {
            db.wal_pages = read_wal(&db.wal, page_size);
        }
        let p1 = db.page(1)?;
        if &p1[..16] != b"SQLite format 3\0" {
            return Err("not an SQLite database".into());
        }
        let (reserved, encoding) = (p1[20] as usize, u32::from_be_bytes([p1[56], p1[57], p1[58], p1[59]]));
        db.usable = page_size - reserved;
        if db.usable < 480 {
            return Err("bad reserved space".into());
        }
        if encoding > 1 {
            return Err("UTF-16 databases are not supported".into());
        }
        Ok(db)
    }

    /// `PRAGMA user_version`.
    pub fn user_version(&self) -> u32 {
        self.page(1).map(|p| u32::from_be_bytes([p[60], p[61], p[62], p[63]])).unwrap_or(0)
    }

    fn page(&self, n: u32) -> R<&[u8]> {
        if n == 0 {
            return Err("page 0".into());
        }
        if let Some(&off) = self.wal_pages.get(&n) {
            return Ok(&self.wal[off..off + self.page_size]);
        }
        let start = (n as usize - 1) * self.page_size;
        self.main.get(start..start + self.page_size).ok_or_else(|| format!("page {n} is past the end of the file"))
    }

    /// Every row of a rowid table, in rowid order. Each row also gets its rowid (returned beside it).
    fn scan(&self, root: u32) -> R<Vec<(i64, Vec<Value>)>> {
        let mut out = Vec::new();
        let mut stack = vec![(root, 0usize)];
        let mut seen = std::collections::HashSet::new();
        while let Some((n, depth)) = stack.pop() {
            if depth > 64 || !seen.insert(n) {
                return Err("corrupt b-tree (cycle)".into());
            }
            let page = self.page(n)?;
            let h = if n == 1 { 100 } else { 0 };
            let kind = page[h];
            let cells = u16::from_be_bytes([page[h + 3], page[h + 4]]) as usize;
            match kind {
                0x0d => {
                    for i in 0..cells {
                        let p = h + 8 + 2 * i;
                        let off = u16::from_be_bytes([*page.get(p).ok_or("bad cell")?, *page.get(p + 1).ok_or("bad cell")?]);
                        let mut c = off as usize;
                        let (len, a) = varint(page, c)?;
                        c += a;
                        let (rowid, b) = varint(page, c)?;
                        c += b;
                        let payload = self.payload(page, c, len as usize)?;
                        out.push((rowid as i64, record(&payload)?));
                    }
                }
                0x05 => {
                    // Children pushed in reverse so they come off the stack left to right.
                    let right = u32::from_be_bytes([page[h + 8], page[h + 9], page[h + 10], page[h + 11]]);
                    stack.push((right, depth + 1));
                    for i in (0..cells).rev() {
                        let p = h + 12 + 2 * i;
                        let off = u16::from_be_bytes([*page.get(p).ok_or("bad cell")?, *page.get(p + 1).ok_or("bad cell")?]) as usize;
                        let child = page.get(off..off + 4).ok_or("bad cell")?;
                        stack.push((u32::from_be_bytes([child[0], child[1], child[2], child[3]]), depth + 1));
                    }
                }
                0x02 | 0x0a => return Err("an index b-tree where a table was expected".into()),
                k => return Err(format!("bad b-tree page type {k:#x} on page {n}")),
            }
        }
        Ok(out)
    }

    /// A cell's payload of `len` bytes starting at `at`, following overflow pages.
    fn payload(&self, page: &[u8], at: usize, len: usize) -> R<Vec<u8>> {
        let u = self.usable;
        let x = u - 35;
        let local = if len <= x {
            len
        } else {
            let m = ((u - 12) * 32 / 255) - 23;
            let k = m + (len - m) % (u - 4);
            if k <= x { k } else { m }
        };
        let mut out = Vec::with_capacity(len);
        out.extend_from_slice(page.get(at..at + local).ok_or("cell runs past its page")?);
        if local < len {
            let p = page.get(at + local..at + local + 4).ok_or("cell runs past its page")?;
            let mut next = u32::from_be_bytes([p[0], p[1], p[2], p[3]]);
            let mut hops = 0;
            while out.len() < len {
                if next == 0 || hops > 1_000_000 {
                    return Err("overflow chain ends early".into());
                }
                let op = self.page(next)?;
                let take = (len - out.len()).min(u - 4);
                out.extend_from_slice(&op[4..4 + take]);
                next = u32::from_be_bytes([op[0], op[1], op[2], op[3]]);
                hops += 1;
            }
        }
        Ok(out)
    }

    /// The `sqlite_schema` rows: (type, name, tbl_name, rootpage, sql).
    fn schema(&self) -> R<Vec<(String, String, u32, String)>> {
        Ok(self
            .scan(1)?
            .into_iter()
            .map(|(_, r)| {
                let get = |i: usize| r.get(i).cloned().unwrap_or(Value::Null);
                (get(0).text(), get(1).text(), get(3).int().unwrap_or(0) as u32, get(4).text())
            })
            .collect())
    }

    /// Whether the database has a table called `name`.
    pub fn has_table(&self, name: &str) -> bool {
        self.schema().map(|s| s.iter().any(|(t, n, _, _)| t == "table" && n.eq_ignore_ascii_case(name))).unwrap_or(false)
    }

    /// Reads the whole table `name`.
    pub fn table(&self, name: &str) -> R<Table> {
        let schema = self.schema()?;
        let (_, _, root, sql) = schema
            .into_iter()
            .find(|(t, n, _, _)| t == "table" && n.eq_ignore_ascii_case(name))
            .ok_or_else(|| format!("no table {name}"))?;
        let cols = parse_create_table(&sql).ok_or_else(|| format!("can't read the definition of table {name}"))?;
        if sql.to_ascii_uppercase().split_whitespace().collect::<Vec<_>>().windows(2).any(|w| w == ["WITHOUT", "ROWID"]) {
            return Err(format!("table {name} is WITHOUT ROWID"));
        }
        let alias = cols.iter().position(|c| c.rowid_alias);
        let rows = self
            .scan(root)?
            .into_iter()
            .map(|(rowid, mut r)| {
                // Rows written before an ALTER TABLE ADD COLUMN are shorter than the table.
                r.resize(cols.len().max(r.len()), Value::Null);
                r.truncate(cols.len());
                if let Some(i) = alias {
                    if r[i] == Value::Null {
                        r[i] = Value::Int(rowid);
                    }
                }
                r
            })
            .collect();
        Ok(Table { columns: cols.into_iter().map(|c| c.name).collect(), rows })
    }
}

/// The page size a WAL file declares, when it has a valid header.
fn wal_page_size(wal: &[u8]) -> Option<usize> {
    if wal.len() < 32 {
        return None;
    }
    let magic = u32::from_be_bytes([wal[0], wal[1], wal[2], wal[3]]);
    if magic & !1 != 0x377f0682 {
        return None;
    }
    let ps = u32::from_be_bytes([wal[8], wal[9], wal[10], wal[11]]) as usize;
    Some(if ps == 1 { 65536 } else { ps })
}

/// The WAL checksum over `data` (a multiple of 8 bytes), continuing from `s`.
fn wal_checksum(data: &[u8], big_endian: bool, mut s: (u32, u32)) -> (u32, u32) {
    for w in data.chunks_exact(8) {
        let word = |b: &[u8]| {
            let a = [b[0], b[1], b[2], b[3]];
            if big_endian { u32::from_be_bytes(a) } else { u32::from_le_bytes(a) }
        };
        s.0 = s.0.wrapping_add(word(&w[0..4])).wrapping_add(s.1);
        s.1 = s.1.wrapping_add(word(&w[4..8])).wrapping_add(s.0);
    }
    s
}

/// The pages of the WAL's committed transactions: for each page, the offset of its newest committed copy. Frames
/// are read while their salt matches the header and the running checksum holds; frames after the last commit frame
/// belong to a transaction still being written and are left out, as SQLite itself does.
fn read_wal(wal: &[u8], page_size: usize) -> HashMap<u32, usize> {
    let mut committed = HashMap::new();
    let be = u32::from_be_bytes([wal[0], wal[1], wal[2], wal[3]]) & 1 == 1;
    let rd = |o: usize| u32::from_be_bytes([wal[o], wal[o + 1], wal[o + 2], wal[o + 3]]);
    let mut sum = wal_checksum(&wal[..24], be, (0, 0));
    if sum != (rd(24), rd(28)) {
        return committed;
    }
    let (salt1, salt2) = (rd(16), rd(20));
    let mut pending = HashMap::new();
    let mut at = 32;
    while at + 24 + page_size <= wal.len() {
        let (pgno, commit) = (rd(at), rd(at + 4));
        if rd(at + 8) != salt1 || rd(at + 12) != salt2 || pgno == 0 {
            break;
        }
        sum = wal_checksum(&wal[at..at + 8], be, sum);
        sum = wal_checksum(&wal[at + 24..at + 24 + page_size], be, sum);
        if sum != (rd(at + 16), rd(at + 20)) {
            break;
        }
        pending.insert(pgno, at + 24);
        if commit != 0 {
            committed.extend(pending.drain());
        }
        at += 24 + page_size;
    }
    committed
}

/// A varint at `at`: (value, length).
fn varint(b: &[u8], at: usize) -> R<(u64, usize)> {
    let mut v: u64 = 0;
    for i in 0..9 {
        let byte = *b.get(at + i).ok_or("varint runs past its page")?;
        if i == 8 {
            return Ok(((v << 8) | byte as u64, 9));
        }
        v = (v << 7) | (byte & 0x7f) as u64;
        if byte & 0x80 == 0 {
            return Ok((v, i + 1));
        }
    }
    unreachable!()
}

/// Decodes a record (header of serial types, then the values).
fn record(p: &[u8]) -> R<Vec<Value>> {
    let (hlen, mut h) = varint(p, 0)?;
    let hlen = hlen as usize;
    if hlen > p.len() {
        return Err("bad record header".into());
    }
    let mut body = hlen;
    let mut out = Vec::new();
    while h < hlen {
        let (t, n) = varint(p, h)?;
        h += n;
        let int = |len: usize, body: usize| -> R<i64> {
            let b = p.get(body..body + len).ok_or("record runs short")?;
            let mut v: i64 = if b[0] & 0x80 != 0 { -1 } else { 0 };
            for &x in b {
                v = (v << 8) | x as i64;
            }
            Ok(v)
        };
        let (v, len) = match t {
            0 => (Value::Null, 0),
            1..=6 => {
                let len = [0, 1, 2, 3, 4, 6, 8][t as usize];
                (Value::Int(int(len, body)?), len)
            }
            7 => {
                let b = p.get(body..body + 8).ok_or("record runs short")?;
                (Value::Real(f64::from_be_bytes(b.try_into().unwrap())), 8)
            }
            8 => (Value::Int(0), 0),
            9 => (Value::Int(1), 0),
            10 | 11 => return Err("reserved serial type".into()),
            t => {
                let len = ((t - 12) / 2) as usize;
                let b = p.get(body..body + len).ok_or("record runs short")?.to_vec();
                (if t % 2 == 0 { Value::Blob(b) } else { Value::Text(b) }, len)
            }
        };
        out.push(v);
        body += len;
    }
    Ok(out)
}

struct ColumnDef {
    name: String,
    rowid_alias: bool,
}

/// Column names from a `CREATE TABLE name (col type constraints, ..., table constraints)` statement.
fn parse_create_table(sql: &str) -> Option<Vec<ColumnDef>> {
    let start = sql.find('(')?;
    let body = &sql[start + 1..];
    let mut parts = Vec::new();
    let (mut depth, mut quote, mut cur) = (0i32, None::<char>, String::new());
    for ch in body.chars() {
        if let Some(q) = quote {
            cur.push(ch);
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' | '`' => {
                quote = Some(ch);
                cur.push(ch);
            }
            '[' => {
                quote = Some(']');
                cur.push(ch);
            }
            '(' => {
                depth += 1;
                cur.push(ch);
            }
            ')' if depth == 0 => {
                parts.push(std::mem::take(&mut cur));
                break;
            }
            ')' => {
                depth -= 1;
                cur.push(ch);
            }
            ',' if depth == 0 => parts.push(std::mem::take(&mut cur)),
            _ => cur.push(ch),
        }
    }
    let mut cols = Vec::new();
    for part in parts {
        let def = part.trim();
        let first = def.split_whitespace().next()?.to_ascii_uppercase();
        if ["CONSTRAINT", "PRIMARY", "UNIQUE", "CHECK", "FOREIGN"].contains(&first.as_str()) {
            continue;
        }
        let (name, rest) = split_name(def)?;
        let upper = rest.to_ascii_uppercase();
        let words: Vec<&str> = upper.split_whitespace().collect();
        let rowid_alias = words.first() == Some(&"INTEGER")
            && words.windows(2).any(|w| w == ["PRIMARY", "KEY"])
            && !words.contains(&"DESC");
        cols.push(ColumnDef { name, rowid_alias });
    }
    (!cols.is_empty()).then_some(cols)
}

/// A column definition's (possibly quoted) name and the rest.
fn split_name(def: &str) -> Option<(String, &str)> {
    let close = match def.chars().next()? {
        '"' => '"',
        '`' => '`',
        '[' => ']',
        '\'' => '\'',
        _ => {
            let end = def.find(char::is_whitespace).unwrap_or(def.len());
            return Some((def[..end].to_string(), &def[end..]));
        }
    };
    let end = def[1..].find(close)? + 1;
    Some((def[1..end].to_string(), &def[end + 1..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/cookies").join(name)
    }

    #[test]
    fn varints() {
        assert_eq!(varint(&[0x05], 0).unwrap(), (5, 1));
        assert_eq!(varint(&[0x81, 0x00], 0).unwrap(), (128, 2));
        assert_eq!(varint(&[0xff; 9], 0).unwrap(), (u64::MAX, 9));
    }

    #[test]
    fn create_table_columns() {
        let c = parse_create_table(
            "CREATE TABLE moz_cookies (id INTEGER PRIMARY KEY, \"originAttributes\" TEXT NOT NULL DEFAULT '', name TEXT, \
             value TEXT, CONSTRAINT moz_uniqueid UNIQUE (name, host, path, originAttributes))",
        )
        .unwrap();
        assert_eq!(c.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["id", "originAttributes", "name", "value"]);
        assert!(c[0].rowid_alias && !c[1].rowid_alias);
    }

    /// `basic.sqlite`: 1024-byte pages, 300 rows (so the table has interior pages), a row whose blob spans
    /// overflow pages, a column added by ALTER TABLE after the first rows, and an INTEGER PRIMARY KEY.
    #[test]
    fn reads_table_with_interior_and_overflow_pages() {
        let db = Db::open_path(&fixture("basic.sqlite")).unwrap();
        assert_eq!(db.user_version(), 7);
        let t = db.table("t").unwrap();
        assert_eq!(t.columns, ["id", "name", "n", "data", "added"]);
        assert_eq!(t.rows.len(), 301);
        let r = &t.rows[0];
        assert_eq!(r[0], Value::Int(1));
        assert_eq!(r[1], Value::Text(b"row 1".to_vec()));
        assert_eq!(r[2], Value::Int(1_000_000_000_001));
        assert_eq!(r[4], Value::Null, "added later by ALTER TABLE");
        let n: Vec<i64> = t.rows.iter().map(|r| r[0].int().unwrap()).collect();
        assert_eq!(n, (1..=301).collect::<Vec<_>>(), "rowid order");
        let big = t.rows.iter().find(|r| r[1] == Value::Text(b"big".to_vec())).unwrap();
        assert_eq!(big[3], Value::Blob((0..10_000u32).map(|i| (i % 251) as u8).collect()));
        assert_eq!(big[4], Value::Text(b"later".to_vec()));
        assert_eq!(t.rows[1][2], Value::Real(2.5));
        assert_eq!(t.rows[2][2], Value::Int(-3));
        let m = db.table("meta").unwrap();
        assert_eq!(m.rows, vec![vec![Value::Text(b"version".to_vec()), Value::Text(b"24".to_vec())]]);
    }

    /// `wal.sqlite` + `wal.sqlite-wal`: rows committed to the WAL and never checkpointed into the main file, one
    /// row updated in the WAL, and a trailing transaction with no commit frame (cut off) that must not be read.
    #[test]
    fn reads_committed_wal_frames() {
        let main_only = Db::open(std::fs::read(fixture("wal.sqlite")).unwrap(), None).unwrap();
        let t0 = main_only.table("c").unwrap();
        assert_eq!(t0.rows.len(), 2);
        let db = Db::open_path(&fixture("wal.sqlite")).unwrap();
        let t = db.table("c").unwrap();
        let names: Vec<String> = t.rows.iter().map(|r| r[t.col("name").unwrap()].text()).collect();
        assert_eq!(names.len(), 52);
        assert_eq!(names[0], "a-updated");
        assert!(names.iter().all(|n| !n.starts_with("uncommitted")));
    }

    #[test]
    fn rejects_non_sqlite() {
        assert!(Db::open(b"hello world, this is not a database at all, really not, no, not at all; padding padding padding padding".to_vec(), None).is_err());
    }
}
