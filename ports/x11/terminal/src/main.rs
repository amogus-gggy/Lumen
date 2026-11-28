use std::{
    collections::VecDeque,
    ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void, CString},
    io,
    mem,
    ptr,
    time::Duration,
};

#[path = "../../../../sdk/abi.rs"]
mod abi;
#[path = "../../../../sdk/sys.rs"]
mod trap;
#[allow(dead_code)]
#[path = "../../../../desktop/src/sys.rs"]
mod sys;

const WIDTH: c_uint = 600;
const HEIGHT: c_uint = 340;
const KEY_PRESS: c_long = 1;
const EXPOSE: c_long = 1 << 15;
const STRUCTURE_NOTIFY: c_long = 1 << 17;
const KEY_PRESS_EVENT: c_int = 2;
const EXPOSE_EVENT: c_int = 12;
const DESTROY_EVENT: c_int = 17;
const XK_BACKSPACE: c_ulong = 0xff08;
const XK_RETURN: c_ulong = 0xff0d;
const XK_KP_ENTER: c_ulong = 0xff8d;

#[repr(C)]
struct XFontStruct {
    ext_data: *mut c_void,
    fid: c_ulong,
}

#[repr(C, align(8))]
struct XEvent {
    bytes: [u8; 192],
}

#[link(name = "X11", kind = "static")]
unsafe extern "C" {
    fn XOpenDisplay(name: *const c_char) -> *mut c_void;
    fn XCloseDisplay(display: *mut c_void) -> c_int;
    fn XDefaultRootWindow(display: *mut c_void) -> c_ulong;
    fn XCreateSimpleWindow(
        display: *mut c_void,
        parent: c_ulong,
        x: c_int,
        y: c_int,
        width: c_uint,
        height: c_uint,
        border_width: c_uint,
        border: c_ulong,
        background: c_ulong,
    ) -> c_ulong;
    fn XStoreName(display: *mut c_void, window: c_ulong, name: *const c_char) -> c_int;
    fn XSelectInput(display: *mut c_void, window: c_ulong, mask: c_long) -> c_int;
    fn XMapRaised(display: *mut c_void, window: c_ulong) -> c_int;
    fn XSetInputFocus(display: *mut c_void, window: c_ulong, revert: c_int, time: c_ulong) -> c_int;
    fn XCreateGC(display: *mut c_void, drawable: c_ulong, mask: c_ulong, values: *mut c_void)
        -> *mut c_void;
    fn XFreeGC(display: *mut c_void, gc: *mut c_void) -> c_int;
    fn XLoadQueryFont(display: *mut c_void, name: *const c_char) -> *mut XFontStruct;
    fn XSetFont(display: *mut c_void, gc: *mut c_void, font: c_ulong) -> c_int;
    fn XSetForeground(display: *mut c_void, gc: *mut c_void, color: c_ulong) -> c_int;
    fn XFillRectangle(
        display: *mut c_void,
        drawable: c_ulong,
        gc: *mut c_void,
        x: c_int,
        y: c_int,
        width: c_uint,
        height: c_uint,
    ) -> c_int;
    fn XDrawString(
        display: *mut c_void,
        drawable: c_ulong,
        gc: *mut c_void,
        x: c_int,
        y: c_int,
        text: *const c_char,
        length: c_int,
    ) -> c_int;
    fn XLookupString(
        event: *mut c_void,
        buffer: *mut c_char,
        length: c_int,
        keysym: *mut c_ulong,
        compose: *mut c_void,
    ) -> c_int;
    fn XPending(display: *mut c_void) -> c_int;
    fn XNextEvent(display: *mut c_void, event: *mut XEvent) -> c_int;
    fn XFlush(display: *mut c_void) -> c_int;
}

struct Terminal {
    display: *mut c_void,
    window: c_ulong,
    gc: *mut c_void,
    lines: VecDeque<String>,
    command: String,
    jobs: Vec<u64>,
    done: bool,
}

impl Terminal {
    fn open(display_name: &str) -> io::Result<Self> {
        let display_cstr = CString::new(display_name)?;
        let display = unsafe { XOpenDisplay(display_cstr.as_ptr()) };
        if display.is_null() {
            return Err(io::Error::other("could not connect to the X11 display"));
        }
        let window = unsafe {
            XCreateSimpleWindow(
                display,
                XDefaultRootWindow(display),
                20,
                20,
                WIDTH,
                HEIGHT,
                1,
                0x536b88,
                0x101721,
            )
        };
        let title = c"Lumen Terminal";
        unsafe {
            XStoreName(display, window, title.as_ptr());
            XSelectInput(display, window, KEY_PRESS | EXPOSE | STRUCTURE_NOTIFY);
        }
        let gc = unsafe { XCreateGC(display, window, 0, ptr::null_mut()) };
        if gc.is_null() {
            unsafe { XCloseDisplay(display) };
            return Err(io::Error::other("could not create the terminal graphics context"));
        }
        let font_name = c"fixed";
        let font = unsafe { XLoadQueryFont(display, font_name.as_ptr()) };
        if !font.is_null() {
            unsafe { XSetFont(display, gc, (*font).fid) };
        }
        unsafe {
            XMapRaised(display, window);
            XSetInputFocus(display, window, 2, 0);
            XFlush(display);
        }
        let mut this = Self {
            display,
            window,
            gc,
            lines: ["Lumen Terminal - run help for commands".into()].into(),
            command: String::new(),
            jobs: Vec::new(),
            done: false,
        };
        println!("lumenterm: connected to X11 display {display_name}");
        this.draw();
        Ok(this)
    }

    fn run(&mut self) {
        while !self.done {
            while unsafe { XPending(self.display) } > 0 {
                let mut event = XEvent { bytes: [0; 192] };
                unsafe { XNextEvent(self.display, &mut event) };
                let kind = unsafe { ptr::read_unaligned(event.bytes.as_ptr().cast::<c_int>()) };
                match kind {
                    EXPOSE_EVENT => self.draw(),
                    KEY_PRESS_EVENT => self.key(&mut event),
                    DESTROY_EVENT => self.done = true,
                    _ => {}
                }
            }
            self.receive_output();
            self.reap();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn key(&mut self, event: &mut XEvent) {
        let mut bytes = [0i8; 16];
        let mut keysym = 0;
        let count = unsafe {
            XLookupString(
                event.bytes.as_mut_ptr().cast(),
                bytes.as_mut_ptr(),
                bytes.len() as c_int,
                &mut keysym,
                ptr::null_mut(),
            )
        }
        .max(0) as usize;
        if keysym == XK_RETURN || keysym == XK_KP_ENTER {
            self.execute();
        } else if keysym == XK_BACKSPACE {
            self.command.pop();
        } else {
            for &byte in &bytes[..count] {
                let byte = byte as u8;
                if byte.is_ascii_graphic() || byte == b' ' {
                    if self.command.len() < 240 {
                        self.command.push(byte as char);
                    }
                }
            }
        }
        self.draw();
    }

    fn execute(&mut self) {
        let command = mem::take(&mut self.command);
        self.append(format!("$ {command}"));
        self.lines.push_back(String::new());
        if command.is_empty() {
            return;
        }
        if command == "exit" {
            self.done = true;
            return;
        }
        if command == "clear" {
            self.lines.clear();
            return;
        }
        let Some(words) = split_words(&command) else {
            self.append("shell: unmatched quote".into());
            return;
        };
        let Some((name, args)) = words.split_first() else {
            return;
        };
        if name == "help" {
            self.append("Direct commands launch /bin/<name>. Examples: ls /bin, sqlite3 /demo.db 'select 42;', bash -c 'echo hello'.".into());
            self.append("Bash runs builtins and scripts. Interactive Bash and child processes need kernel PTY and fork support.".into());
            return;
        }
        let path = if name.starts_with('/') {
            name.clone()
        } else {
            format!("/bin/{name}")
        };
        let arguments = args.iter().map(String::as_str).collect::<Vec<_>>();
        match sys::spawn(&path, &arguments, u64::MAX, sys::CAPTURE) {
            Ok(pid) => self.jobs.push(pid),
            Err(error) => self.append(format!("{name}: {error}")),
        }
    }

    fn receive_output(&mut self) {
        let mut data = [0u8; abi::IPC_MAX];
        while let Some((sender, size)) = sys::message(&mut data) {
            if self.jobs.contains(&(sender as u64)) {
                let text = String::from_utf8_lossy(&data[..size]);
                self.append_bytes(&text);
            }
        }
    }

    fn reap(&mut self) {
        let mut finished = Vec::new();
        self.jobs.retain(|&pid| match sys::wait(pid, true) {
            Ok(status) => {
                finished.push(status);
                false
            }
            Err(error) => error.raw_os_error() == Some(11),
        });
        for status in finished {
            self.append(format!("[exit {status}]"));
        }
    }

    fn append(&mut self, text: String) {
        self.lines.push_back(text);
        while self.lines.len() > 128 {
            self.lines.pop_front();
        }
    }

    fn append_bytes(&mut self, text: &str) {
        for chunk in text.split_inclusive('\n') {
            if let Some(line) = self.lines.back_mut() {
                line.push_str(&chunk.trim_end_matches(['\r', '\n']));
            }
            if chunk.ends_with('\n') {
                self.lines.push_back(String::new());
            }
            if self.lines.len() > 128 {
                self.lines.pop_front();
            }
        }
    }

    fn draw(&mut self) {
        unsafe {
            XSetForeground(self.display, self.gc, 0x101721);
            XFillRectangle(self.display, self.window, self.gc, 0, 0, WIDTH, HEIGHT);
            XSetForeground(self.display, self.gc, 0xd8e2f0);
        }
        let visible = self.lines.len().saturating_sub(20);
        for (row, line) in self.lines.iter().skip(visible).take(20).enumerate() {
            draw_text(self.display, self.window, self.gc, 8, 18 + row as c_int * 14, line);
        }
        unsafe { XSetForeground(self.display, self.gc, 0x8dc8ff) };
        draw_text(
            self.display,
            self.window,
            self.gc,
            8,
            HEIGHT as c_int - 10,
            &format!("> {}", self.command),
        );
        unsafe { XFlush(self.display) };
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        unsafe {
            XFreeGC(self.display, self.gc);
            XCloseDisplay(self.display);
        }
    }
}

fn draw_text(display: *mut c_void, window: c_ulong, gc: *mut c_void, x: c_int, y: c_int, text: &str) {
    let bytes = text.as_bytes();
    let bytes = &bytes[..bytes.len().min(100)];
    unsafe {
        XDrawString(
            display,
            window,
            gc,
            x,
            y,
            bytes.as_ptr().cast(),
            bytes.len() as c_int,
        );
    }
}

fn split_words(line: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut escaped = false;
    for ch in line.chars() {
        if escaped {
            word.push(ch);
            escaped = false;
        } else if ch == '\\' && quote != Some('\'') {
            escaped = true;
        } else if quote == Some(ch) {
            quote = None;
        } else if quote.is_none() && matches!(ch, '\'' | '"') {
            quote = Some(ch);
        } else if quote.is_none() && ch.is_whitespace() {
            if !word.is_empty() {
                words.push(mem::take(&mut word));
            }
        } else {
            word.push(ch);
        }
    }
    if escaped || quote.is_some() {
        return None;
    }
    if !word.is_empty() {
        words.push(word);
    }
    Some(words)
}

fn main() {
    let args = std::env::args().collect::<Vec<_>>();
    let display = args
        .windows(2)
        .find(|pair| pair[0] == "-display")
        .map(|pair| pair[1].clone())
        .or_else(|| std::env::var("DISPLAY").ok())
        .unwrap_or_else(|| ":0".into());
    match Terminal::open(&display) {
        Ok(mut terminal) => terminal.run(),
        Err(error) => {
            eprintln!("lumenterm: {error}");
            std::process::exit(1);
        }
    }
}
