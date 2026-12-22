//! What the runtime cannot do in JavaScript: files, local time, the
//! environment, and compiling a chunk given to `load`.
//!
//! There is one native function, `__lua(op, ...)`. A failed file operation
//! gives `[message, errno]`.

use std::cell::RefCell;
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::{self, IsTerminal, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::time::Instant;

use zipp_plugin_api::abi::*;

/// How a program ended.
#[derive(Default)]
pub struct Outcome {
    pub code: i32,
    pub message: Option<String>,
}

struct Stream {
    /// `None` for standard input.
    file: Option<File>,
    readable: bool,
    writable: bool,
    /// Bytes read ahead, from `at`.
    ahead: Vec<u8>,
    at: usize,
    /// Bytes to be written.
    behind: Vec<u8>,
    eof: bool,
}

pub struct State {
    /// The script and its arguments.
    args: Vec<String>,
    coroutines: bool,
    /// The main chunk, compiled, until the runtime takes it.
    main: RefCell<String>,
    started: Instant,
    streams: RefCell<Vec<Option<Stream>>>,
    pub outcome: RefCell<Option<Outcome>>,
}

type IoResult<T> = Result<T, (String, i32)>;

fn io_error(e: io::Error) -> (String, i32) {
    let (text, code) = match e.kind() {
        io::ErrorKind::NotFound => ("No such file or directory", 2),
        io::ErrorKind::PermissionDenied => ("Permission denied", 13),
        io::ErrorKind::AlreadyExists => ("File exists", 17),
        io::ErrorKind::InvalidInput => ("Invalid argument", 22),
        _ => return (e.to_string(), e.raw_os_error().unwrap_or(5)),
    };
    (text.to_owned(), code)
}

fn bad_file<T>() -> IoResult<T> {
    Err(("Bad file descriptor".into(), 9))
}

impl Stream {
    fn new(file: Option<File>, readable: bool, writable: bool) -> Stream {
        Stream { file, readable, writable, ahead: Vec::new(), at: 0, behind: Vec::new(), eof: false }
    }

    fn flush(&mut self) -> IoResult<()> {
        if self.behind.is_empty() {
            return Ok(());
        }
        let bytes = std::mem::take(&mut self.behind);
        match &mut self.file {
            Some(f) => f.write_all(&bytes).map_err(io_error),
            None => Ok(()),
        }
    }

    /// Reads more. False at the end.
    fn fill(&mut self) -> IoResult<bool> {
        if !self.readable {
            return bad_file();
        }
        self.flush()?;
        if self.at > 0 {
            self.ahead.drain(..self.at);
            self.at = 0;
        }
        let have = self.ahead.len();
        self.ahead.resize(have + 32768, 0);
        let got = match &mut self.file {
            Some(f) => f.read(&mut self.ahead[have..]),
            None => io::stdin().lock().read(&mut self.ahead[have..]),
        };
        self.ahead.truncate(have + *got.as_ref().unwrap_or(&0));
        match got {
            Ok(n) => {
                self.eof = n == 0;
                Ok(n > 0)
            }
            Err(e) => Err(io_error(e)),
        }
    }

    fn take(&mut self, n: usize) -> Vec<u8> {
        let v = self.ahead[self.at..self.at + n].to_vec();
        self.at += n;
        v
    }

    /// Up to `n` bytes, or all of them. `None` at the end.
    fn read(&mut self, n: Option<usize>) -> IoResult<Option<Vec<u8>>> {
        let left = |s: &Stream| s.ahead.len() - s.at;
        while left(self) < n.unwrap_or(usize::MAX).max(1) {
            if !self.fill()? {
                break;
            }
        }
        let have = left(self);
        if have == 0 {
            return Ok(None);
        }
        Ok(Some(self.take(n.unwrap_or(have).min(have))))
    }

    fn line(&mut self, keep: bool) -> IoResult<Option<Vec<u8>>> {
        let mut from = 0;
        loop {
            let rest = &self.ahead[self.at..];
            if let Some(i) = rest[from..].iter().position(|&b| b == b'\n') {
                let mut v = self.take(from + i + 1);
                if !keep {
                    v.pop();
                }
                return Ok(Some(v));
            }
            from = rest.len();
            if !self.fill()? {
                let have = self.ahead.len() - self.at;
                return Ok((have > 0).then(|| self.take(have)));
            }
        }
    }

    fn peek(&mut self) -> IoResult<Option<u8>> {
        if self.at == self.ahead.len() && !self.fill()? {
            return Ok(None);
        }
        Ok(self.ahead.get(self.at).copied())
    }

    /// The longest text that may start a numeral, as the reference
    /// implementation reads one.
    fn number(&mut self) -> IoResult<Vec<u8>> {
        let mut out = Vec::new();
        while self.peek()?.is_some_and(|c| c.is_ascii_whitespace() || c == 11) {
            self.at += 1;
        }
        let one = |s: &mut Stream, out: &mut Vec<u8>, set: &[u8]| -> IoResult<bool> {
            match s.peek()? {
                Some(c) if set.contains(&c) && out.len() < 200 => {
                    out.push(c);
                    s.at += 1;
                    Ok(true)
                }
                _ => Ok(false),
            }
        };
        one(self, &mut out, b"+-")?;
        let mut digits: &[u8] = b"0123456789";
        let mut exponent: &[u8] = b"eE";
        let mut count = 0;
        if one(self, &mut out, b"0")? {
            if one(self, &mut out, b"xX")? {
                digits = b"0123456789abcdefABCDEF";
                exponent = b"pP";
            } else {
                count = 1;
            }
        }
        while one(self, &mut out, digits)? {
            count += 1;
        }
        if one(self, &mut out, b".")? {
            while one(self, &mut out, digits)? {
                count += 1;
            }
        }
        if count > 0 && one(self, &mut out, exponent)? {
            one(self, &mut out, b"+-")?;
            while one(self, &mut out, b"0123456789")? {}
        }
        Ok(out)
    }

    fn write(&mut self, bytes: &[u8]) -> IoResult<()> {
        if !self.writable {
            return bad_file();
        }
        if self.at < self.ahead.len() {
            // Writing goes on where reading stopped.
            let unread = (self.ahead.len() - self.at) as i64;
            if let Some(f) = &mut self.file {
                f.seek(SeekFrom::Current(-unread)).map_err(io_error)?;
            }
        }
        self.ahead.clear();
        self.at = 0;
        self.behind.extend_from_slice(bytes);
        if self.behind.len() > 65536 {
            self.flush()?;
        }
        Ok(())
    }

    fn seek(&mut self, whence: i64, offset: i64) -> IoResult<u64> {
        self.flush()?;
        let unread = (self.ahead.len() - self.at) as i64;
        self.ahead.clear();
        self.at = 0;
        let to = match whence {
            0 if offset < 0 => return Err(("Invalid argument".into(), 22)),
            0 => SeekFrom::Start(offset as u64),
            1 => SeekFrom::Current(offset - unread),
            _ => SeekFrom::End(offset),
        };
        match &mut self.file {
            Some(f) => f.seek(to).map_err(io_error),
            None => Err(("Illegal seek".into(), 29)),
        }
    }
}

fn open(path: &str, mode: &str) -> IoResult<Stream> {
    let plus = mode.contains('+');
    let mut o = OpenOptions::new();
    let (read, write) = match mode.as_bytes()[0] {
        b'r' => {
            o.read(true).write(plus);
            (true, plus)
        }
        b'w' => {
            o.write(true).create(true).truncate(true).read(plus);
            (plus, true)
        }
        _ => {
            o.append(true).create(true).read(plus);
            (plus, true)
        }
    };
    let file = o.open(path).map_err(io_error)?;
    if file.metadata().is_ok_and(|m| m.is_dir()) && write {
        return Err(("Is a directory".into(), 21));
    }
    Ok(Stream::new(Some(file), read, write))
}

// ---- time ----

/// The C library's `struct tm`, with room for the fields some systems add.
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Tm {
    /// sec, min, hour, mday, mon, year, wday, yday, isdst
    f: [i32; 9],
    more: [u64; 6],
}

#[cfg(windows)]
mod c {
    use super::Tm;
    pub type Time = i64;
    extern "C" {
        fn _localtime64_s(tm: *mut Tm, t: *const Time) -> i32;
        fn _gmtime64_s(tm: *mut Tm, t: *const Time) -> i32;
        fn _mktime64(tm: *mut Tm) -> Time;
        pub fn strftime(out: *mut u8, max: usize, format: *const u8, tm: *const Tm) -> usize;
    }
    pub unsafe fn local(t: Time, tm: &mut Tm) -> bool {
        _localtime64_s(tm, &t) == 0
    }
    pub unsafe fn utc(t: Time, tm: &mut Tm) -> bool {
        _gmtime64_s(tm, &t) == 0
    }
    pub unsafe fn make(tm: &mut Tm) -> Time {
        _mktime64(tm)
    }
}

#[cfg(unix)]
mod c {
    use super::Tm;
    pub type Time = std::ffi::c_long;
    extern "C" {
        fn localtime_r(t: *const Time, tm: *mut Tm) -> *mut Tm;
        fn gmtime_r(t: *const Time, tm: *mut Tm) -> *mut Tm;
        fn mktime(tm: *mut Tm) -> Time;
        pub fn strftime(out: *mut u8, max: usize, format: *const u8, tm: *const Tm) -> usize;
    }
    pub unsafe fn local(t: Time, tm: &mut Tm) -> bool {
        !localtime_r(&t, tm).is_null()
    }
    pub unsafe fn utc(t: Time, tm: &mut Tm) -> bool {
        !gmtime_r(&t, tm).is_null()
    }
    pub unsafe fn make(tm: &mut Tm) -> Time {
        mktime(tm)
    }
}

fn broken_down(t: i64, utc: bool) -> Option<Tm> {
    let mut tm = Tm::default();
    let t = c::Time::try_from(t).ok()?;
    let ok = unsafe { if utc { c::utc(t, &mut tm) } else { c::local(t, &mut tm) } };
    ok.then_some(tm)
}

fn format_time(format: &[u8], tm: &Tm) -> Option<Vec<u8>> {
    let mut f = Vec::with_capacity(format.len() + 2);
    // Never empty, so that a result of no length is an error.
    f.push(b' ');
    f.extend_from_slice(format);
    f.push(0);
    if f[..f.len() - 1].contains(&0) {
        return None;
    }
    let mut out = vec![0u8; 256 + 64 * format.len()];
    let n = unsafe { c::strftime(out.as_mut_ptr(), out.len(), f.as_ptr(), tm) };
    (n > 0).then(|| out[1..n].to_vec())
}

// ---- the native function ----

struct Call<'a> {
    host: &'a ZippHostVtable,
    vm: *mut c_void,
    args: &'a [ZippVal],
}

impl Call<'_> {
    fn bytes(&self, i: usize) -> Vec<u8> {
        let mut b = ZippOwnedBuf::empty();
        match self.args.get(i) {
            Some(&v) if (self.host.vm_str_to_latin1)(self.vm, v, &mut b) == ZippStatus::Ok as i32 => b.to_vec_and_free(),
            _ => Vec::new(),
        }
    }

    /// A file name: bytes that are UTF-8, or else one character each.
    fn path(&self, i: usize) -> String {
        String::from_utf8(self.bytes(i)).unwrap_or_else(|e| e.into_bytes().iter().map(|&b| b as char).collect())
    }

    fn number(&self, i: usize) -> f64 {
        let mut n = 0.0;
        if let Some(&v) = self.args.get(i) {
            (self.host.vm_to_number)(self.vm, v, &mut n);
        }
        n
    }

    fn truthy(&self, i: usize) -> bool {
        self.args.get(i).is_some_and(|&v| (self.host.vm_truthy)(self.vm, v) != 0)
    }

    fn string(&self, b: &[u8]) -> ZippVal {
        (self.host.vm_alloc_latin1)(self.vm, b.as_ptr(), b.len())
    }

    /// An array of `n` items. It is kept alive while they are made.
    fn list(&self, n: usize, item: impl Fn(usize) -> ZippVal) -> ZippVal {
        let list = (self.host.vm_alloc_array)(self.vm, std::ptr::null(), 0);
        let depth = (self.host.vm_root_push)(self.vm, list);
        for i in 0..n {
            (self.host.vm_array_push)(self.vm, list, item(i));
        }
        (self.host.vm_root_pop)(self.vm, depth);
        list
    }

    fn failure(&self, e: (String, i32)) -> ZippVal {
        self.list(2, |i| if i == 0 { self.string(e.0.as_bytes()) } else { zipp_val_int(e.1) })
    }

    fn done(&self, r: IoResult<()>) -> ZippVal {
        match r {
            Ok(()) => ZIPP_VAL_TRUE,
            Err(e) => self.failure(e),
        }
    }

    fn bytes_or_none(&self, r: IoResult<Option<Vec<u8>>>) -> ZippVal {
        match r {
            Ok(Some(b)) => self.string(&b),
            Ok(None) => ZIPP_VAL_UNDEFINED,
            Err(e) => self.failure(e),
        }
    }

    fn fields(&self, tm: &Tm) -> ZippVal {
        self.list(tm.f.len(), |i| zipp_val_int(tm.f[i]))
    }
}

extern "C" fn native(
    host: *const ZippHostVtable,
    vm: *mut c_void,
    user_data: *mut c_void,
    argc: u32,
    argv: *const ZippVal,
    out_ret: *mut ZippVal,
) -> i32 {
    let state = unsafe { &*(user_data as *const State) };
    let args = if argc == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(argv, argc as usize) } };
    let c = Call { host: unsafe { &*host }, vm, args };
    let r = run(state, &c);
    unsafe { *out_ret = r };
    ZippStatus::Ok as i32
}

fn run(state: &State, c: &Call) -> ZippVal {
    let op = c.number(0) as i32;
    if (c.host.vm_is_sandbox)(c.vm) != 0 && matches!(op, 2 | 12 | 13 | 14 | 15 | 18) {
        return if matches!(op, 14 | 15 | 18) {
            ZIPP_VAL_UNDEFINED
        } else {
            c.failure(("Operation not permitted".into(), 1))
        };
    }
    let mut streams = state.streams.borrow_mut();
    let id = c.number(1) as usize;
    let closed = || c.failure(("Bad file descriptor".into(), 9));
    if matches!(op, 3..=8 | 10) && streams.get(id).is_none_or(Option::is_none) {
        return closed();
    }
    match op {
        0 => {
            let b = c.bytes(2);
            (c.host.vm_write_output)(c.vm, b.as_ptr(), b.len());
            ZIPP_VAL_UNDEFINED
        }
        1 => {
            let o = crate::Request {
                src: &c.bytes(1),
                name: &c.bytes(2),
                base: c.number(3) as u64,
                coroutines: state.coroutines,
                closed: false,
            };
            match crate::compile_chunk(o) {
                Ok(js) => (c.host.vm_alloc_str)(c.vm, js.as_ptr(), js.len()),
                Err(e) => c.string(&[b"\x01", e.as_slice()].concat()),
            }
        }
        2 => match open(&c.path(1), &c.path(2)) {
            Ok(s) => {
                // Numbers of closed files are used again.
                let free = (3..streams.len()).find(|&i| streams[i].is_none());
                let i = free.unwrap_or_else(|| {
                    streams.push(None);
                    streams.len() - 1
                });
                streams[i] = Some(s);
                zipp_val_int(i as i32)
            }
            Err(e) => c.failure(e),
        },
        3 => {
            let n = c.number(2);
            let s = streams[id].as_mut().unwrap();
            if n == 0.0 {
                // Only a test for the end.
                return c.bytes_or_none(s.peek().map(|p| p.map(|_| Vec::new())));
            }
            c.bytes_or_none(s.read((n > 0.0).then_some(n as usize)))
        }
        4 => {
            let keep = c.truthy(2);
            c.bytes_or_none(streams[id].as_mut().unwrap().line(keep))
        }
        6 => c.bytes_or_none(streams[id].as_mut().unwrap().number().map(Some)),
        7 => {
            let b = c.bytes(2);
            if id == 2 {
                (c.host.vm_write_stderr)(c.vm, b.as_ptr(), b.len());
                return ZIPP_VAL_TRUE;
            }
            c.done(streams[id].as_mut().unwrap().write(&b))
        }
        8 => match streams[id].as_mut().unwrap().seek(c.number(2) as i64, c.number(3) as i64) {
            Ok(at) => zipp_val_f64(at as f64),
            Err(e) => c.failure(e),
        },
        9 => match streams.get_mut(id).and_then(Option::take) {
            Some(mut s) => c.done(s.flush()),
            None => closed(),
        },
        10 => {
            if id == 1 {
                let _ = io::stdout().flush();
            }
            c.done(streams[id].as_mut().unwrap().flush())
        }
        12 => {
            let p = PathBuf::from(c.path(1));
            c.done(if p.is_dir() { std::fs::remove_dir(&p) } else { std::fs::remove_file(&p) }.map_err(io_error))
        }
        13 => c.done(std::fs::rename(c.path(1), c.path(2)).map_err(io_error)),
        14 => {
            let dir = std::env::temp_dir();
            for _ in 0..100 {
                let p = dir.join(format!("lua_{:x}", seed()));
                if File::options().write(true).create_new(true).open(&p).is_ok() {
                    return c.string(p.to_string_lossy().as_bytes());
                }
            }
            ZIPP_VAL_UNDEFINED
        }
        15 => match std::env::var_os(c.path(1)) {
            Some(v) => c.string(v.to_string_lossy().as_bytes()),
            None => ZIPP_VAL_UNDEFINED,
        },
        16 => zipp_val_f64(state.started.elapsed().as_secs_f64()),
        17 => {
            let mut tm = Tm::default();
            // year, month, day, hour, minute, second, daylight saving
            for (i, &f) in [5, 4, 3, 2, 1, 0, 8].iter().enumerate() {
                tm.f[f] = c.number(i + 1) as i32;
            }
            // Whether -1 is the second before 1970 or an error, the field
            // that is always computed tells.
            tm.f[6] = -1;
            let t = unsafe { c::make(&mut tm) };
            if tm.f[6] < 0 {
                return ZIPP_VAL_UNDEFINED;
            }
            c.list(2, |i| if i == 0 { zipp_val_f64(t as f64) } else { c.fields(&tm) })
        }
        18 => match std::fs::read(c.path(1)) {
            Ok(b) => c.string(&b),
            Err(_) => ZIPP_VAL_UNDEFINED,
        },
        19 => {
            let Some(tm) = broken_down(c.number(2) as i64, c.truthy(3)) else { return ZIPP_VAL_UNDEFINED };
            let format = c.bytes(1);
            if format.is_empty() {
                return c.fields(&tm);
            }
            match format_time(&format, &tm) {
                Some(b) => c.string(&b),
                None => ZIPP_VAL_UNDEFINED,
            }
        }
        20 => zipp_val_bool(io::stdout().is_terminal()),
        21 => zipp_val_f64((seed() >> 11) as f64),
        22 => c.list(state.args.len(), |i| c.string(state.args[i].as_bytes())),
        23 => {
            for s in streams.iter_mut().flatten() {
                let _ = s.flush();
            }
            let message = c.args.get(2).is_some_and(|&v| !zipp_val_is_undefined(v));
            *state.outcome.borrow_mut() = Some(Outcome {
                code: c.number(1) as i32,
                message: message.then(|| String::from_utf8_lossy(&c.bytes(2)).into_owned()),
            });
            ZIPP_VAL_UNDEFINED
        }
        24 => {
            let js = format!("({})", state.main.take());
            (c.host.vm_alloc_str)(c.vm, js.as_ptr(), js.len())
        }
        _ => ZIPP_VAL_UNDEFINED,
    }
}

/// A number that differs from run to run.
fn seed() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    std::collections::hash_map::RandomState::new().build_hasher().finish()
}

impl State {
    pub fn new(args: Vec<String>, coroutines: bool, main: String) -> State {
        let streams = vec![
            Some(Stream::new(None, true, false)),
            Some(Stream::new(None, false, true)),
            Some(Stream::new(None, false, true)),
        ];
        State {
            args,
            coroutines,
            main: RefCell::new(main),
            started: Instant::now(),
            streams: RefCell::new(streams),
            outcome: RefCell::new(None),
        }
    }

    /// The declaration of the native function for a run with this state.
    pub fn decl(&self) -> ZippNativeDecl {
        ZippNativeDecl {
            name: ZippSlice::from_static_str("__lua"),
            arity: 1,
            func: native,
            user_data: self as *const State as *mut c_void,
        }
    }
}
