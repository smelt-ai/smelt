//! 系统快速查看（macOS Quick Look，Finder 里按空格出来的那个面板）：视频、音频、PDF、Office、
//! 超大文本都由系统预览，文件不进内存。其它系统没有同类面板，交给默认应用打开。
//!
//! 面板只认响应链上的「控制者」（`QLPreviewPanelController`）给它数据。GPUI 的窗口和应用代理不是，
//! 第一次用时给这两个类补上控制者的三个方法（和 Electron 的 `previewFile` 一样落在窗口上），
//! 数据来源是一个只装一条 URL 的对象。只在主线程用。

#[cfg(target_os = "macos")]
pub(crate) fn show(path: &str) -> Result<(), String> {
    mac::show(path)
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn show(_path: &str) -> Result<(), String> {
    Err("quick look is only available on macOS".into())
}

#[cfg(target_os = "macos")]
mod mac {
    use std::cell::Cell;
    use std::ffi::CString;

    use objc::declare::ClassDecl;
    use objc::rc::autoreleasepool;
    use objc::runtime::{BOOL, Class, NO, Object, Sel, YES};
    use objc::{Encode as _, class, msg_send, sel, sel_impl};

    // `QLPreviewPanel` 在 Quartz.framework（QuickLookUI）里，链上它运行时才找得到这个类。
    #[link(name = "Quartz", kind = "framework")]
    unsafe extern "C" {}

    unsafe extern "C" {
        fn class_addMethod(
            cls: *const Class,
            name: Sel,
            imp: *const std::ffi::c_void,
            types: *const std::ffi::c_char,
        ) -> BOOL;
    }

    thread_local! {
        /// 数据来源对象：常驻，换文件只换它的 URL。
        static SOURCE: Cell<*mut Object> = const { Cell::new(std::ptr::null_mut()) };
        /// 补过控制者方法的类，同一个类只补一次。
        static PATCHED: Cell<Vec<usize>> = const { Cell::new(Vec::new()) };
    }

    pub(super) fn show(path: &str) -> Result<(), String> {
        if !std::path::Path::new(path).exists() {
            return Err(format!("file not found: {path}"));
        }
        // SAFETY: 在主线程调用（host 的动作处理，GPUI App 上下文）。source 和 url 都判过非空；
        // ivar "url" 注册时声明为 *mut Object，换值时新的先 retain、旧的 release 一次。
        // QLPreviewPanel 先用 Class::get 探测过，各消息的参数和返回类型与 AppKit/Quick Look
        // 的声明一致。
        autoreleasepool(|| unsafe {
            let source = source()?;
            let url = file_url(path)?;
            let old: *mut Object = *(*source).get_ivar::<*mut Object>("url");
            let _: *mut Object = msg_send![url, retain];
            (*source).set_ivar::<*mut Object>("url", url);
            if !old.is_null() {
                let _: () = msg_send![old, release];
            }

            let app: *mut Object = msg_send![class!(NSApplication), sharedApplication];
            let delegate: *mut Object = msg_send![app, delegate];
            patch_controller(delegate);
            let key: *mut Object = msg_send![app, keyWindow];
            patch_controller(key);
            let main: *mut Object = msg_send![app, mainWindow];
            patch_controller(main);

            let Some(panel_class) = Class::get("QLPreviewPanel") else {
                return Err("Quick Look is unavailable".into());
            };
            let panel: *mut Object = msg_send![panel_class, sharedPreviewPanel];
            if panel.is_null() {
                return Err("Quick Look is unavailable".into());
            }
            let visible: BOOL = msg_send![panel, isVisible];
            if visible == NO {
                let _: () = msg_send![panel, updateController];
                let _: () = msg_send![panel, makeKeyAndOrderFront: std::ptr::null_mut::<Object>()];
            }
            let _: () = msg_send![panel, reloadData];
            Ok(())
        })
    }

    unsafe fn file_url(path: &str) -> Result<*mut Object, String> {
        let c = CString::new(path).map_err(|_| "invalid path".to_string())?;
        // SAFETY: c 以 0 结尾、调用期间有效；返回的 NSString 已 autorelease，下面判空。
        let string: *mut Object =
            unsafe { msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()] };
        if string.is_null() {
            return Err("invalid path".into());
        }
        // SAFETY: string 判过非空；返回的 NSURL 已 autorelease，下面判空。
        let url: *mut Object = unsafe { msg_send![class!(NSURL), fileURLWithPath: string] };
        if url.is_null() {
            return Err("invalid path".into());
        }
        Ok(url)
    }

    /// 只装一条 URL 的数据来源（`QLPreviewPanelDataSource`；`NSURL` 本身就是可预览项）。
    unsafe fn source() -> Result<*mut Object, String> {
        let existing = SOURCE.with(Cell::get);
        if !existing.is_null() {
            return Ok(existing);
        }
        let class = match Class::get("SmeltQuickLookSource") {
            Some(class) => class,
            None => {
                let mut decl = ClassDecl::new("SmeltQuickLookSource", class!(NSObject))
                    .ok_or_else(|| "Quick Look source class".to_string())?;
                decl.add_ivar::<*mut Object>("url");
                extern "C" fn count(this: &Object, _: Sel, _panel: *mut Object) -> isize {
                    // SAFETY: this 是这个类的实例，ivar "url" 注册时声明为 *mut Object。
                    let url: *mut Object = unsafe { *this.get_ivar("url") };
                    if url.is_null() { 0 } else { 1 }
                }
                extern "C" fn item(
                    this: &Object,
                    _: Sel,
                    _panel: *mut Object,
                    _index: isize,
                ) -> *mut Object {
                    // SAFETY: this 是这个类的实例，ivar "url" 注册时声明为 *mut Object。
                    unsafe { *this.get_ivar("url") }
                }
                // SAFETY: 两个回调的签名与 QLPreviewPanelDataSource 这两个方法的参数、
                // 返回类型一致。
                unsafe {
                    decl.add_method(
                        sel!(numberOfPreviewItemsInPreviewPanel:),
                        count as extern "C" fn(&Object, Sel, *mut Object) -> isize,
                    );
                    decl.add_method(
                        sel!(previewPanel:previewItemAtIndex:),
                        item as extern "C" fn(&Object, Sel, *mut Object, isize) -> *mut Object,
                    );
                }
                decl.register()
            }
        };
        // SAFETY: class 是上面注册或取到的 NSObject 子类；new 返回 +1 的实例，判过空后常驻。
        let object: *mut Object = unsafe { msg_send![class, new] };
        if object.is_null() {
            return Err("Quick Look source".into());
        }
        // SAFETY: object 判过非空，是这个类的实例；ivar "url" 声明为 *mut Object。
        unsafe { (*object).set_ivar::<*mut Object>("url", std::ptr::null_mut()) };
        SOURCE.with(|cell| cell.set(object));
        Ok(object)
    }

    /// 给 `target` 的类补上 `QLPreviewPanelController` 的三个方法：接管面板、开始时挂上数据来源、
    /// 结束时撤下。类自己已有同名方法时 `class_addMethod` 不覆盖。
    unsafe fn patch_controller(target: *mut Object) {
        if target.is_null() {
            return;
        }
        // SAFETY: target 判过非空，是 AppKit 对象；class 消息返回它的类。
        let class: *const Class = unsafe { msg_send![target, class] };
        let key = class as usize;
        let done = PATCHED.with(|cell| {
            let list = cell.take();
            let done = list.contains(&key);
            cell.set(list);
            done
        });
        if done {
            return;
        }
        extern "C" fn accepts(_: &Object, _: Sel, _panel: *mut Object) -> BOOL {
            YES
        }
        extern "C" fn begin(_: &Object, _: Sel, panel: *mut Object) {
            let source = SOURCE.with(Cell::get);
            // SAFETY: Quick Look 在主线程回调；source 是常驻的数据来源对象，为空时发 nil 也合法。
            unsafe {
                let _: () = msg_send![panel, setDataSource: source];
            }
        }
        extern "C" fn end(_: &Object, _: Sel, panel: *mut Object) {
            // SAFETY: Quick Look 在主线程回调；传 nil 清掉数据来源。
            unsafe {
                let _: () = msg_send![panel, setDataSource: std::ptr::null_mut::<Object>()];
            }
        }
        // 返回值 `BOOL` 的类型编码随架构不同（arm64 是 `B`，x86_64 是 `c`）。
        let accepts_types = CString::new(format!("{}@:@", BOOL::encode().as_str()))
            .expect("type encoding has no NUL");
        // SAFETY: class 判过非空；三个回调的签名与各自的类型编码一致（BOOL 的编码按架构取），
        // 编码字符串以 0 结尾、调用期间有效。
        unsafe {
            class_addMethod(
                class,
                sel!(acceptsPreviewPanelControl:),
                accepts as extern "C" fn(&Object, Sel, *mut Object) -> BOOL as *const _,
                accepts_types.as_ptr(),
            );
            class_addMethod(
                class,
                sel!(beginPreviewPanelControl:),
                begin as extern "C" fn(&Object, Sel, *mut Object) as *const _,
                c"v@:@".as_ptr(),
            );
            class_addMethod(
                class,
                sel!(endPreviewPanelControl:),
                end as extern "C" fn(&Object, Sel, *mut Object) as *const _,
                c"v@:@".as_ptr(),
            );
        }
        PATCHED.with(|cell| {
            let mut list = cell.take();
            list.push(key);
            cell.set(list);
        });
    }
}
