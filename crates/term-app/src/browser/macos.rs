//! `WKWebView` が firstResponder になるとキー入力を先に消費し winit に届かないため、
//! `NSEvent` ローカルモニターで登録済み子 `NSWindow` 宛ての keyDown を AppKit のディスパッチ前に判定する。
//! 判定ロジックは親からハンドラとして注入する（このモジュールは親を参照しない）。

use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_void};
use std::marker::PhantomData;
use std::rc::Rc;

type Id = *mut c_void;
type Sel = *mut c_void;

/// `(keyCode, charactersIgnoringModifiers, modifierFlags)` を受け取り、消費するなら `true` を返す
pub type KeyHandler = Rc<dyn Fn(u16, Option<&str>, usize) -> bool>;

#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Sel;
    fn objc_msgSend();
    static _NSConcreteGlobalBlock: c_void;
}

#[repr(C)]
struct BlockDescriptor {
    reserved: usize,
    size: usize,
    signature: *const c_char,
}

#[repr(C)]
struct GlobalBlock {
    isa: *const c_void,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(*const GlobalBlock, Id) -> Id,
    descriptor: *const BlockDescriptor,
}

// SAFETY: 不変の静的データのみを指す（ObjC のグローバルブロックと同じ扱い）
unsafe impl Sync for BlockDescriptor {}
unsafe impl Sync for GlobalBlock {}

const BLOCK_IS_GLOBAL: i32 = 1 << 28;
const BLOCK_HAS_SIGNATURE: i32 = 1 << 30;
/// NSEventMaskKeyDown = 1 << NSEventTypeKeyDown(10)
const NS_EVENT_MASK_KEY_DOWN: u64 = 1 << 10;

static DESCRIPTOR: BlockDescriptor = BlockDescriptor {
    reserved: 0,
    size: size_of::<GlobalBlock>(),
    // NSEvent *(^)(NSEvent *)
    signature: c"@16@?0@8".as_ptr(),
};

/// キャプチャを持たないグローバルブロック。`Block_copy` されても複製・解放されないためリークしない
static MONITOR_BLOCK: GlobalBlock = GlobalBlock {
    isa: &raw const _NSConcreteGlobalBlock,
    flags: BLOCK_IS_GLOBAL | BLOCK_HAS_SIGNATURE,
    reserved: 0,
    invoke: on_key_down,
    descriptor: &DESCRIPTOR,
};

#[derive(Default)]
struct Registry {
    monitor: usize,
    entries: Vec<(usize, KeyHandler)>,
}

thread_local! {
    static REGISTRY: RefCell<Registry> = RefCell::default();
}

unsafe fn sel(name: &CStr) -> Sel {
    unsafe { sel_registerName(name.as_ptr()) }
}

unsafe fn msg0(obj: Id, sel: Sel) -> Id {
    let f: unsafe extern "C" fn(Id, Sel) -> Id =
        unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
    unsafe { f(obj, sel) }
}

/// keyDown を受けたウィンドウにハンドラが登録されていれば判定し、消費時は nil を返して WebView に渡さない
unsafe extern "C" fn on_key_down(_block: *const GlobalBlock, event: Id) -> Id {
    if event.is_null() {
        return event;
    }
    unsafe {
        let window = msg0(event, sel(c"window"));
        // 判定中に登録解除されても借用が衝突しないよう、ハンドラを複製してから借用を手放す
        let handler = REGISTRY
            .try_with(|r| {
                r.borrow()
                    .entries
                    .iter()
                    .find(|(w, _)| *w == window as usize)
                    .map(|(_, h)| Rc::clone(h))
            })
            .ok()
            .flatten();
        let Some(handler) = handler else {
            return event;
        };
        // IME 変換中の Esc 等は WebView に任せる
        if has_marked_text(window) {
            return event;
        }
        let key_code: unsafe extern "C" fn(Id, Sel) -> u16 =
            std::mem::transmute(objc_msgSend as *const c_void);
        let modifier_flags: unsafe extern "C" fn(Id, Sel) -> usize =
            std::mem::transmute(objc_msgSend as *const c_void);
        let utf8: unsafe extern "C" fn(Id, Sel) -> *const c_char =
            std::mem::transmute(objc_msgSend as *const c_void);

        let code = key_code(event, sel(c"keyCode"));
        let flags = modifier_flags(event, sel(c"modifierFlags"));
        let ns_chars = msg0(event, sel(c"charactersIgnoringModifiers"));
        let c_chars = if ns_chars.is_null() {
            std::ptr::null()
        } else {
            utf8(ns_chars, sel(c"UTF8String"))
        };
        let chars = (!c_chars.is_null())
            .then(|| CStr::from_ptr(c_chars).to_str().ok())
            .flatten();

        if handler(code, chars, flags) {
            std::ptr::null_mut()
        } else {
            event
        }
    }
}

unsafe fn has_marked_text(window: Id) -> bool {
    if window.is_null() {
        return false;
    }
    unsafe {
        let responder = msg0(window, sel(c"firstResponder"));
        if responder.is_null() {
            return false;
        }
        let responds: unsafe extern "C" fn(Id, Sel, Sel) -> i8 =
            std::mem::transmute(objc_msgSend as *const c_void);
        let has_marked: unsafe extern "C" fn(Id, Sel) -> i8 =
            std::mem::transmute(objc_msgSend as *const c_void);
        let sel_has_marked = sel(c"hasMarkedText");
        responds(responder, sel(c"respondsToSelector:"), sel_has_marked) != 0
            && has_marked(responder, sel_has_marked) != 0
    }
}

/// `NSApp sendAction:action to:nil from:nil` で firstResponder に編集アクションを送る。処理されたら `true`
pub fn send_action(action: &CStr) -> bool {
    unsafe {
        let app = msg0(
            objc_getClass(c"NSApplication".as_ptr()),
            sel(c"sharedApplication"),
        );
        if app.is_null() {
            return false;
        }
        let send: unsafe extern "C" fn(Id, Sel, Sel, Id, Id) -> i8 =
            std::mem::transmute(objc_msgSend as *const c_void);
        send(
            app,
            sel(c"sendAction:to:from:"),
            sel(action),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        ) != 0
    }
}

/// 登録中のみ有効。drop で登録解除し、最後の 1 件ならモニター自体も外す
pub struct KeyMonitorGuard {
    ns_window: usize,
    // REGISTRY はスレッドローカルなので、別スレッドで drop されないよう !Send / !Sync にする
    _not_send: PhantomData<*const ()>,
}

impl Drop for KeyMonitorGuard {
    fn drop(&mut self) {
        let _ = REGISTRY.try_with(|r| {
            let mut r = r.borrow_mut();
            r.entries.retain(|(w, _)| *w != self.ns_window);
            if r.entries.is_empty() && r.monitor != 0 {
                unsafe {
                    let remove: unsafe extern "C" fn(Id, Sel, Id) =
                        std::mem::transmute(objc_msgSend as *const c_void);
                    remove(
                        objc_getClass(c"NSEvent".as_ptr()),
                        sel(c"removeMonitor:"),
                        r.monitor as Id,
                    );
                }
                r.monitor = 0;
            }
        });
    }
}

/// `ns_view` を持つ `NSWindow` 宛ての keyDown を `handler` で判定する。メインスレッドから呼ぶこと
pub fn register(ns_view: *mut c_void, handler: KeyHandler) -> Option<KeyMonitorGuard> {
    unsafe {
        let ns_window = msg0(ns_view, sel(c"window"));
        if ns_window.is_null() {
            return None;
        }
        REGISTRY
            .try_with(|r| {
                let mut r = r.borrow_mut();
                if r.monitor == 0 {
                    let add: unsafe extern "C" fn(Id, Sel, u64, *const GlobalBlock) -> Id =
                        std::mem::transmute(objc_msgSend as *const c_void);
                    r.monitor = add(
                        objc_getClass(c"NSEvent".as_ptr()),
                        sel(c"addLocalMonitorForEventsMatchingMask:handler:"),
                        NS_EVENT_MASK_KEY_DOWN,
                        &MONITOR_BLOCK,
                    ) as usize;
                }
                (r.monitor != 0).then(|| {
                    r.entries.push((ns_window as usize, handler));
                    KeyMonitorGuard {
                        ns_window: ns_window as usize,
                        _not_send: PhantomData,
                    }
                })
            })
            .ok()
            .flatten()
    }
}
