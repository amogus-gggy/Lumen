//! Foreground and background process lifetimes. Only the boot CPU schedules
//! userspace. Registry access happens with interrupts disabled.
use core::{
    ffi::{CStr, c_char},
    ptr, slice,
};

use crate::{abi, bindings, ramfs};

use super::{
    DEAD, Thread, accounts, arch, current_thread, elf, free_thread, graphics, memory, spawn_thread,
    syscalls::Process,
    terminal::{Queue, Stream},
    threads, threads_length,
};

const MAX_PROCESSES: usize = 24;
const ARGS_MAX: usize = abi::ARGUMENT_LIMIT;
const PATH_MAX: usize = abi::PATH_LIMIT;

#[derive(Clone, Copy)]
pub struct Identity {
    pub account: abi::Account,
    pub parent: u64,
    pub seat: bool,
    pub captured: bool,
    pub terminal: bool,
}

#[derive(Clone, Copy)]
struct Entry {
    tid: u64,
    thread: *mut Thread,
    identity: Identity,
}

struct TerminalQueue {
    tid: u64,
    input: Stream<4096>,
    output: Queue<4096>,
    mode: u64,
    line: [u8; 1024],
    length: usize,
    eof: bool,
}
impl TerminalQueue {
    const EMPTY: Self = Self {
        tid: 0,
        input: Stream::new(),
        output: Queue::new(),
        mode: abi::TTY_CANONICAL | abi::TTY_ECHO | abi::TTY_MAP_CR,
        line: [0; 1024],
        length: 0,
        eof: false,
    };
}
static mut TERMINALS: [TerminalQueue; MAX_PROCESSES] =
    [const { TerminalQueue::EMPTY }; MAX_PROCESSES];

static mut ENTRIES: [Option<Entry>; MAX_PROCESSES] = [None; MAX_PROCESSES];

pub fn identity(tid: u64) -> Option<Identity> {
    find(tid).map(|entry| entry.identity)
}

fn find(tid: u64) -> Option<Entry> {
    let entries = unsafe { &*(&raw const ENTRIES) };
    entries
        .iter()
        .flatten()
        .find(|entry| entry.tid == tid)
        .copied()
}

fn spawn(path: &CStr, args: &[u8], identity: Identity) -> Result<u64, i64> {
    let entries = unsafe { &mut *(&raw mut ENTRIES) };
    let slot = entries
        .iter_mut()
        .find(|entry| entry.is_none())
        .ok_or(-11_i64)?;

    let program = path.to_bytes();
    let (directory, size) = ramfs::stat(program).map_err(super::syscalls::fs_error)?;
    if directory || size == 0 {
        return Err(-8);
    }
    let mut magic = [0; 4];
    if ramfs::read(program, &mut magic, 0) != 4 || magic != *b"\x7fELF" {
        return Err(-8);
    }
    let image = unsafe {
        elf::load(
            path.as_ptr(),
            path.to_bytes_with_nul(),
            args,
            size as u64,
            identity.account,
        )
    }
    .map_err(|error| if error == -6 { -12 } else { -8 })?;

    let process = unsafe { bindings::kmalloc(size_of::<Process>() as u64) }.cast::<Process>();
    if process.is_null() {
        return Err(-12);
    }

    let child = unsafe { spawn_thread(image.entry, image.space.0) };
    if child.is_null() {
        unsafe { bindings::kfree(process.cast()) };
        return Err(-12);
    }
    unsafe {
        (*child).process = process.cast();
        (*(*child).context).cs = 0x1b;
        (*(*child).context).ss = 0x23;
        (*(*child).context).registers[7] = image.stack;
        process.write(Process::new(image.space, image.brk, identity));
        let tid = (*child).tid;
        if identity.terminal {
            let queues = &mut *(&raw mut TERMINALS);
            let queue = queues
                .iter_mut()
                .find(|q| q.tid == 0)
                .expect("terminal slots match process slots");
            *queue = TerminalQueue::EMPTY;
            queue.tid = tid;
        }
        *slot = Some(Entry {
            tid,
            thread: child,
            identity,
        });
        Ok(tid)
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn lumen_exec_elf(
    path: *const c_char,
    path_len: usize,
    arguments: *const u8,
    arguments_len: usize,
    _size: u64,
) -> i64 {
    let name = unsafe { slice::from_raw_parts(path.cast(), path_len) };
    let args = unsafe { slice::from_raw_parts(arguments, arguments_len) };
    let path = match CStr::from_bytes_with_nul(name) {
        Ok(path) => path,
        Err(_) => return -1,
    };
    let parent = unsafe { (*current_thread).tid };
    let identity = Identity {
        account: accounts::ROOT,
        parent,
        seat: true,
        captured: false,
        terminal: false,
    };
    match spawn(path, args, identity) {
        Ok(child) => wait(parent, child, false),
        Err(-2) => -2,
        Err(-11 | -12) => -6,
        Err(_) => -1,
    }
}

pub fn spawn_from(
    parent: u64,
    caller: Identity,
    cr3: u64,
    name: &[u8],
    args_address: u64,
    args_len: u64,
    requested_uid: u64,
    flags: u64,
) -> i64 {
    if args_len > ARGS_MAX as u64
        || name.len() > PATH_MAX
        || flags & !(abi::SPAWN_SEAT | abi::SPAWN_CAPTURE | abi::SPAWN_TERMINAL) != 0
        || flags & (abi::SPAWN_CAPTURE | abi::SPAWN_TERMINAL)
            == (abi::SPAWN_CAPTURE | abi::SPAWN_TERMINAL)
    {
        return -22;
    }
    if caller.account.uid != 0
        && requested_uid != u64::MAX
        && requested_uid != u64::from(caller.account.uid)
    {
        return -1;
    }
    let account = if requested_uid == u64::MAX {
        caller.account
    } else {
        let Some(account) = u32::try_from(requested_uid).ok().and_then(accounts::lookup) else {
            return -2;
        };
        account
    };
    if flags & abi::SPAWN_SEAT != 0 && !caller.seat {
        return -1;
    }
    let mut path = [0; PATH_MAX + 1];
    path[..name.len()].copy_from_slice(name);
    let result = CStr::from_bytes_with_nul(&path[..name.len() + 1]);
    let Ok(path) = result else { return -22 };
    let mut args = [0; ARGS_MAX];
    let args = &mut args[..args_len as usize];
    if !memory::copy_in(cr3, args_address, args) {
        return -14;
    }
    match spawn(
        path,
        args,
        Identity {
            parent,
            account,
            seat: flags & abi::SPAWN_SEAT != 0,
            captured: flags & abi::SPAWN_CAPTURE != 0,
            terminal: flags & abi::SPAWN_TERMINAL != 0,
        },
    ) {
        Ok(tid) => tid as i64,
        Err(error) => error,
    }
}

// Feed the terminal slave only from the process that created it.  The ring is
// owned by the slave process and survives across individual read calls.
pub fn terminal_input(parent: u64, child: u64, cr3: u64, address: u64, len: u64) -> i64 {
    let Some(entry) = find(child).filter(|e| e.identity.parent == parent && e.identity.terminal)
    else {
        return -3;
    };
    if unsafe { (*entry.thread).state == DEAD } {
        return -32;
    }
    let queues = unsafe { &mut *(&raw mut TERMINALS) };
    let Some(queue) = queues.iter_mut().find(|q| q.tid == child) else {
        return -3;
    };
    if queue.input.is_closed() {
        return -32;
    }
    let mut bytes = [0u8; 256];
    let count = (len as usize).min(bytes.len());
    if !memory::copy_in(cr3, address, &mut bytes[..count]) {
        return -14;
    }
    for (index, &byte) in bytes[..count].iter().enumerate() {
        if !queue.feed(byte) {
            return if index == 0 { -11 } else { index as i64 };
        }
    }
    count as i64
}

impl TerminalQueue {
    fn feed(&mut self, mut byte: u8) -> bool {
        if self.eof {
            return false;
        }
        if byte == b'\r' && self.mode & abi::TTY_MAP_CR != 0 {
            byte = b'\n';
        }
        let echo = self.mode & abi::TTY_ECHO != 0;
        if echo && self.output.space() < 3 {
            return false;
        }
        if self.mode & abi::TTY_CANONICAL == 0 {
            if self.input.push(&[byte]) == 0 {
                return false;
            }
        } else {
            match byte {
                8 | 127 => {
                    if self.length != 0 {
                        self.length -= 1;
                        if echo {
                            self.output.push(b"\x08");
                        }
                    }
                    return true;
                }
                b'\n' | 4 => {
                    if self.input.space() < self.length + usize::from(byte == b'\n') {
                        return false;
                    }
                    self.input.push(&self.line[..self.length]);
                    if byte == 4 {
                        self.eof = self.length == 0;
                        self.length = 0;
                        return true;
                    }
                    self.length = 0;
                    self.input.push(&[byte]);
                }
                _ => {
                    if self.length == self.line.len() {
                        return true;
                    }
                    self.line[self.length] = byte;
                    self.length += 1;
                }
            }
        }
        if echo {
            self.output.push(&[byte]);
        }
        true
    }
}

pub fn terminal_mode(tid: u64, set: u64, mode: u64) -> i64 {
    let queues = unsafe { &mut *(&raw mut TERMINALS) };
    let Some(queue) = queues.iter_mut().find(|q| q.tid == tid) else {
        return -25;
    };
    if set != 0 {
        if mode & !7 != 0 {
            return -22;
        }
        if mode & abi::TTY_CANONICAL == 0 && queue.length != 0 {
            if queue.input.space() < queue.length {
                return -11;
            }
            queue.input.push(&queue.line[..queue.length]);
            queue.length = 0;
        }
        queue.mode = mode;
    }
    queue.mode as i64
}

pub fn terminal_read(tid: u64, output: &mut [u8]) -> Option<usize> {
    let queues = unsafe { &mut *(&raw mut TERMINALS) };
    let queue = queues.iter_mut().find(|q| q.tid == tid)?;
    if let Some(count) = queue.input.pop(output) {
        return Some(count);
    }
    if core::mem::take(&mut queue.eof) {
        Some(0)
    } else {
        None
    }
}

pub fn terminal_close_input(parent: u64, child: u64) -> i64 {
    if !find(child).is_some_and(|e| e.identity.parent == parent && e.identity.terminal) {
        return -3;
    }
    let queues = unsafe { &mut *(&raw mut TERMINALS) };
    let Some(queue) = queues.iter_mut().find(|q| q.tid == child) else {
        return -3;
    };
    queue.input.close();
    0
}

pub fn terminal_readable(tid: u64) -> bool {
    let queues = unsafe { &*(&raw const TERMINALS) };
    queues
        .iter()
        .find(|q| q.tid == tid)
        .is_some_and(|q| q.eof || q.input.readable())
}

pub fn terminal_writable(tid: u64) -> bool {
    let queues = unsafe { &*(&raw const TERMINALS) };
    queues
        .iter()
        .find(|q| q.tid == tid)
        .is_some_and(|q| q.output.space() != 0)
}

pub fn terminal_write(tid: u64, data: &[u8]) -> usize {
    let queues = unsafe { &mut *(&raw mut TERMINALS) };
    queues
        .iter_mut()
        .find(|q| q.tid == tid)
        .map_or(0, |q| q.output.push(data))
}

pub fn terminal_output(parent: u64, child: u64, cr3: u64, address: u64, len: u64) -> i64 {
    let Some(entry) = find(child).filter(|e| e.identity.parent == parent && e.identity.terminal)
    else {
        return -3;
    };
    let mut bytes = [0u8; 256];
    let capacity = (len as usize).min(bytes.len());
    if !memory::valid(cr3, address, capacity, memory::WRITE) {
        return -14;
    }
    let queues = unsafe { &mut *(&raw mut TERMINALS) };
    let Some(queue) = queues.iter_mut().find(|q| q.tid == child) else {
        return -3;
    };
    let count = queue.output.pop(&mut bytes[..capacity]);
    if count == 0 && capacity != 0 && unsafe { (*entry.thread).state } != DEAD {
        return -11;
    }
    memory::copy_out(cr3, address, &bytes[..count]);
    count as i64
}

pub fn wait(parent: u64, child: u64, nonblocking: bool) -> i64 {
    let Some(entry) = find(child).filter(|entry| entry.identity.parent == parent) else {
        return -10;
    };
    unsafe {
        while ptr::addr_of!((*entry.thread).state).read_volatile() != DEAD {
            if nonblocking {
                return -11;
            }
            arch::wait_for_interrupt();
        }
        let status = (*entry.thread).exit_code;
        reap(entry);
        status
    }
}

pub fn terminate_children(parent: u64) {
    loop {
        let child = {
            let entries = unsafe { &*(&raw const ENTRIES) };
            entries
                .iter()
                .flatten()
                .find(|entry| entry.identity.parent == parent)
                .copied()
        };
        let Some(child) = child else { break };
        terminate_children(child.tid);
        graphics::release(child.tid);
        unsafe {
            reap(child);
        }
    }
}

unsafe fn reap(entry: Entry) {
    if let Some(queue) = unsafe { &mut *(&raw mut TERMINALS) }
        .iter_mut()
        .find(|q| q.tid == entry.tid)
    {
        *queue = TerminalQueue::EMPTY;
    }
    let child = entry.thread;
    let entries = unsafe { &mut *(&raw mut ENTRIES) };
    if let Some(slot) = entries
        .iter_mut()
        .find(|slot| slot.is_some_and(|value| value.tid == entry.tid))
    {
        *slot = None;
    }
    unsafe {
        let count = threads_length;
        for i in 0..count {
            if *threads.add(i) == child {
                ptr::copy(threads.add(i + 1), threads.add(i), count - i - 1);
                threads_length = count - 1;
                break;
            }
        }
        let process = (*child).process.cast::<Process>();
        process.drop_in_place();
        bindings::kfree(process.cast());
        free_thread(child);
    }
}

#[repr(C)]
struct Message {
    target: u64,
    sender: u64,
    bytes: *mut u8,
    length: u64,
}

unsafe extern "C" {
    fn kipc_alloc_payload(size: u64) -> *mut u8;
    fn kipc_free_message(message: *const Message);
    fn kipc_send(message: Message) -> bool;
    fn kipc_poll(message: *mut Message) -> bool;
}

pub fn send(tid: u64, caller: Identity, cr3: u64, target: u64, address: u64, length: u64) -> i64 {
    if length == 0 || length > abi::IPC_MAX as u64 {
        return -22;
    }
    let permitted = match identity(target) {
        Some(target) => caller.account.uid == 0 || caller.account.uid == target.account.uid,
        None => caller.account.uid == 0,
    };
    if !permitted {
        return -13;
    }
    let bytes = unsafe { kipc_alloc_payload(length) };
    if bytes.is_null() {
        return -12;
    }
    let message = Message {
        target,
        sender: tid,
        bytes,
        length,
    };
    let data = unsafe { slice::from_raw_parts_mut(bytes, length as usize) };
    if !memory::copy_in(cr3, address, data) {
        unsafe {
            kipc_free_message(&message);
        }
        return -14;
    }
    let copy = Message { ..message };
    if unsafe { kipc_send(message) } {
        1
    } else {
        unsafe {
            kipc_free_message(&copy);
        }
        -3
    }
}

pub fn receive(cr3: u64, address: u64, capacity: u64, sender: u64) -> i64 {
    let mut message = core::mem::MaybeUninit::<Message>::uninit();
    if !unsafe { kipc_poll(message.as_mut_ptr()) } {
        return 0;
    }
    let message = unsafe { message.assume_init() };
    let length = message.length as usize;
    let bytes = unsafe { slice::from_raw_parts(message.bytes, length) };
    let result = if message.length > capacity {
        -90
    } else if !memory::copy_out(cr3, address, bytes)
        || (sender != 0 && !memory::copy_out(cr3, sender, &message.sender.to_ne_bytes()))
    {
        -14
    } else {
        message.length as i64
    };
    unsafe {
        kipc_free_message(&message);
    }
    result
}
