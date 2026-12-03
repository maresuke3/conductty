//! macOS の `.app` バンドル実行時に `UNUserNotificationCenter` で通知を出し、
//! 通知クリック時に Conductty 本体を最前面化して対象ペインへフォーカスを移す。

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{CStr, CString, c_char, c_void};
    use std::sync::{Mutex, OnceLock};

    use term_core::layout::PaneId;
    use winit::event_loop::EventLoopProxy;

    use crate::UserEvent;

    type Id = *mut c_void;
    type Class = *mut c_void;
    type Sel = *mut c_void;

    #[link(name = "objc", kind = "dylib")]
    #[link(name = "UserNotifications", kind = "framework")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> Class;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_msgSend();
        fn objc_allocateClassPair(superclass: Class, name: *const c_char, extra: usize) -> Class;
        fn objc_registerClassPair(cls: Class);
        fn class_addMethod(cls: Class, name: Sel, imp: *const c_void, types: *const c_char)
        -> bool;
    }

    #[repr(C)]
    struct BlockLiteral0 {
        isa: *const c_void,
        flags: i32,
        reserved: i32,
        invoke: unsafe extern "C" fn(*mut c_void),
    }

    static NOTIFY_PROXY: OnceLock<Mutex<Option<EventLoopProxy<UserEvent>>>> = OnceLock::new();
    static DELEGATE_OBJ: OnceLock<usize> = OnceLock::new();
    static REQ_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

    unsafe fn msg0(obj: Id, sel: Sel) -> Id {
        let f: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
        unsafe { f(obj, sel) }
    }

    unsafe fn msg1_id(obj: Id, sel: Sel, a1: Id) -> Id {
        let f: unsafe extern "C" fn(Id, Sel, Id) -> Id =
            unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
        unsafe { f(obj, sel, a1) }
    }

    unsafe fn msg1_cstr(obj: Id, sel: Sel, a1: *const c_char) -> Id {
        let f: unsafe extern "C" fn(Id, Sel, *const c_char) -> Id =
            unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
        unsafe { f(obj, sel, a1) }
    }

    unsafe fn msg1_bool(obj: Id, sel: Sel, a1: i8) {
        let f: unsafe extern "C" fn(Id, Sel, i8) =
            unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
        unsafe { f(obj, sel, a1) }
    }

    unsafe fn msg2_id(obj: Id, sel: Sel, a1: Id, a2: Id) -> Id {
        let f: unsafe extern "C" fn(Id, Sel, Id, Id) -> Id =
            unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
        unsafe { f(obj, sel, a1, a2) }
    }

    unsafe fn msg2_usize_id(obj: Id, sel: Sel, a1: usize, a2: Id) {
        let f: unsafe extern "C" fn(Id, Sel, usize, Id) =
            unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
        unsafe { f(obj, sel, a1, a2) }
    }

    unsafe fn msg3_id(obj: Id, sel: Sel, a1: Id, a2: Id, a3: Id) -> Id {
        let f: unsafe extern "C" fn(Id, Sel, Id, Id, Id) -> Id =
            unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
        unsafe { f(obj, sel, a1, a2, a3) }
    }

    unsafe fn nsstring(s: &str) -> Id {
        let Ok(c) = CString::new(s) else {
            return std::ptr::null_mut();
        };
        unsafe {
            let cls = objc_getClass(c"NSString".as_ptr());
            let sel = sel_registerName(c"stringWithUTF8String:".as_ptr());
            msg1_cstr(cls, sel, c.as_ptr())
        }
    }

    /// `.app` バンドルとして起動しているときのみ `true`（`target/debug` 単体実行時は `false`）。
    pub fn has_bundle_identifier() -> bool {
        unsafe {
            let cls = objc_getClass(c"NSBundle".as_ptr());
            if cls.is_null() {
                return false;
            }
            let main_bundle = msg0(cls, sel_registerName(c"mainBundle".as_ptr()));
            if main_bundle.is_null() {
                return false;
            }
            let ident = msg0(main_bundle, sel_registerName(c"bundleIdentifier".as_ptr()));
            !ident.is_null()
        }
    }

    unsafe extern "C" fn did_receive_response(
        _self: Id,
        _cmd: Sel,
        _center: Id,
        response: Id,
        completion_handler: *mut c_void,
    ) {
        unsafe {
            let ns_app_cls = objc_getClass(c"NSApplication".as_ptr());
            if !ns_app_cls.is_null() {
                let app = msg0(ns_app_cls, sel_registerName(c"sharedApplication".as_ptr()));
                if !app.is_null() {
                    msg1_bool(
                        app,
                        sel_registerName(c"activateIgnoringOtherApps:".as_ptr()),
                        1,
                    );
                }
            }

            if !response.is_null() {
                let req = msg0(response, sel_registerName(c"notification".as_ptr()));
                let req = if !req.is_null() {
                    msg0(req, sel_registerName(c"request".as_ptr()))
                } else {
                    std::ptr::null_mut()
                };
                let content = if !req.is_null() {
                    msg0(req, sel_registerName(c"content".as_ptr()))
                } else {
                    std::ptr::null_mut()
                };
                let user_info = if !content.is_null() {
                    msg0(content, sel_registerName(c"userInfo".as_ptr()))
                } else {
                    std::ptr::null_mut()
                };
                if !user_info.is_null() {
                    let key = nsstring("pane_id");
                    let val = msg1_id(user_info, sel_registerName(c"objectForKey:".as_ptr()), key);
                    if !val.is_null() {
                        let f: unsafe extern "C" fn(Id, Sel) -> *const c_char =
                            std::mem::transmute(objc_msgSend as *const c_void);
                        let cstr = f(val, sel_registerName(c"UTF8String".as_ptr()));
                        if !cstr.is_null()
                            && let Ok(s) = CStr::from_ptr(cstr).to_str()
                            && let Ok(pane_id) = s.parse::<PaneId>()
                            && let Some(lock) = NOTIFY_PROXY.get()
                            && let Ok(guard) = lock.lock()
                            && let Some(proxy) = guard.as_ref()
                        {
                            let _ = proxy.send_event(UserEvent::NotificationClicked(pane_id));
                        }
                    }
                }
            }

            if !completion_handler.is_null() {
                let block = &*(completion_handler as *const BlockLiteral0);
                (block.invoke)(completion_handler);
            }
        }
    }

    pub fn init(proxy: EventLoopProxy<UserEvent>) {
        if !has_bundle_identifier() {
            return;
        }
        let cell = NOTIFY_PROXY.get_or_init(|| Mutex::new(Some(proxy)));
        if let Ok(mut guard) = cell.lock()
            && guard.is_none()
        {
            *guard = None;
        }

        unsafe {
            let center_cls = objc_getClass(c"UNUserNotificationCenter".as_ptr());
            if center_cls.is_null() {
                return;
            }
            let center = msg0(
                center_cls,
                sel_registerName(c"currentNotificationCenter".as_ptr()),
            );
            if center.is_null() {
                return;
            }

            let delegate = *DELEGATE_OBJ.get_or_init(|| {
                let ns_obj = objc_getClass(c"NSObject".as_ptr());
                let cls_name = c"ConducttyNotificationDelegate";
                let mut cls = objc_getClass(cls_name.as_ptr());
                if cls.is_null() {
                    cls = objc_allocateClassPair(ns_obj, cls_name.as_ptr(), 0);
                    if !cls.is_null() {
                        let sel = sel_registerName(
                            c"userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:".as_ptr(),
                        );
                        class_addMethod(
                            cls,
                            sel,
                            did_receive_response as *const c_void,
                            c"v@:@@@?".as_ptr(),
                        );
                        objc_registerClassPair(cls);
                    }
                }
                if cls.is_null() {
                    return 0;
                }
                let obj = msg0(cls, sel_registerName(c"new".as_ptr()));
                obj as usize
            });
            if delegate != 0 {
                msg1_id(
                    center,
                    sel_registerName(c"setDelegate:".as_ptr()),
                    delegate as Id,
                );
            }
            // Badge (1) | Sound (2) | Alert (4) = 7
            msg2_usize_id(
                center,
                sel_registerName(c"requestAuthorizationWithOptions:completionHandler:".as_ptr()),
                7,
                std::ptr::null_mut(),
            );
        }
    }

    pub fn send(title: &str, body: &str, pane_id: Option<PaneId>) -> bool {
        if !has_bundle_identifier() {
            return false;
        }
        unsafe {
            let center_cls = objc_getClass(c"UNUserNotificationCenter".as_ptr());
            let content_cls = objc_getClass(c"UNMutableNotificationContent".as_ptr());
            let req_cls = objc_getClass(c"UNNotificationRequest".as_ptr());
            if center_cls.is_null() || content_cls.is_null() || req_cls.is_null() {
                return false;
            }
            let center = msg0(
                center_cls,
                sel_registerName(c"currentNotificationCenter".as_ptr()),
            );
            let content = msg0(content_cls, sel_registerName(c"new".as_ptr()));
            if center.is_null() || content.is_null() {
                return false;
            }

            let ns_title = nsstring(title);
            let ns_body = nsstring(body);
            msg1_id(content, sel_registerName(c"setTitle:".as_ptr()), ns_title);
            msg1_id(content, sel_registerName(c"setBody:".as_ptr()), ns_body);

            let sound_cls = objc_getClass(c"UNNotificationSound".as_ptr());
            if !sound_cls.is_null() {
                let sound = msg0(sound_cls, sel_registerName(c"defaultSound".as_ptr()));
                if !sound.is_null() {
                    msg1_id(content, sel_registerName(c"setSound:".as_ptr()), sound);
                }
            }

            if let Some(pid) = pane_id {
                let dict_cls = objc_getClass(c"NSDictionary".as_ptr());
                if !dict_cls.is_null() {
                    let val = nsstring(&pid.to_string());
                    let key = nsstring("pane_id");
                    let dict = msg2_id(
                        dict_cls,
                        sel_registerName(c"dictionaryWithObject:forKey:".as_ptr()),
                        val,
                        key,
                    );
                    if !dict.is_null() {
                        msg1_id(content, sel_registerName(c"setUserInfo:".as_ptr()), dict);
                    }
                }
            }

            let id_num = REQ_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let req_id = nsstring(&format!("conductty-notify-{id_num}"));
            let request = msg3_id(
                req_cls,
                sel_registerName(c"requestWithIdentifier:content:trigger:".as_ptr()),
                req_id,
                content,
                std::ptr::null_mut(),
            );
            let _ = msg0(content, sel_registerName(c"release".as_ptr()));
            if request.is_null() {
                return false;
            }
            msg2_id(
                center,
                sel_registerName(c"addNotificationRequest:withCompletionHandler:".as_ptr()),
                request,
                std::ptr::null_mut(),
            );
            true
        }
    }
}

#[cfg(target_os = "macos")]
pub use imp::{init, send};

#[cfg(not(target_os = "macos"))]
pub fn init(_proxy: winit::event_loop::EventLoopProxy<crate::UserEvent>) {}

#[cfg(not(target_os = "macos"))]
pub fn send(_title: &str, _body: &str, _pane_id: Option<term_core::layout::PaneId>) -> bool {
    false
}

#[cfg(test)]
mod tests {
    #[test]
    fn non_bundle_process_does_not_crash_on_send() {
        #[cfg(target_os = "macos")]
        {
            assert!(!super::imp::has_bundle_identifier());
            assert!(!super::send("conductty", "test", Some(1)));
        }
    }
}
