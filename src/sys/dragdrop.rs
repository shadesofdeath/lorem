//! OLE drop target for files and folders dragged from Explorer (§15).
//!
//! [`register`] makes a window accept `CF_HDROP` drags and reports them to the
//! dispatcher as [`Event::DragEnter`], [`Event::DragOver`], [`Event::DragLeave`] and
//! [`Event::Drop`] (client coordinates of that window). The thread that owns the
//! window must have OLE initialised ([`super::com::OleGuard`]); OLE calls the target
//! on that thread from its message loop.
//!
//! Protocol: data without files gets no effect and no events. Otherwise `DragEnter`
//! decides the effect (`Some(1)` → copy, anything else → none), every `DragOver`
//! may change it (`Some(1)` → copy, other `Some(_)` → none, `None` → unchanged),
//! and the drag ends with exactly one `Drop` (while accepted) or `DragLeave`.

use std::cell::RefCell;
use std::path::PathBuf;

use windows::core::IUnknownImpl;
use windows::Win32::Foundation::POINTL;
use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{
    IDropTarget, IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop, CF_HDROP,
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::System::Threading::GetCurrentThreadId;

use super::clipboard::{decode_hdrop, read_hglobal};
use super::window::{dispatch, Event, WindowId};
use super::SysResult;

/// A window registered as a drop target; the registration is revoked on drop. Drop
/// it before the window is destroyed (on `Event::Destroy` at the latest).
pub struct DropTarget {
    win: WindowId,
    /// Our reference to the COM object; OLE holds its own until revoked.
    _target: IDropTarget,
}

/// Makes `win` accept files and folders dropped from Explorer. Call it on the thread
/// that owns the window, after OLE was initialised there. Fails if the window is
/// already registered.
pub fn register(win: WindowId) -> SysResult<DropTarget> {
    let target: IDropTarget = Handler::new(win).into();
    // SAFETY: RegisterDragDrop takes its own reference to `target` and fails cleanly
    // for invalid windows, double registration or a thread without OleInitialize.
    unsafe { RegisterDragDrop(win.hwnd(), &target)? };
    Ok(DropTarget {
        win,
        _target: target,
    })
}

impl Drop for DropTarget {
    fn drop(&mut self) {
        // SAFETY: revokes the registration made by `register`; fails harmlessly when
        // the window is already gone.
        unsafe {
            let _ = RevokeDragDrop(self.win.hwnd());
        }
    }
}

/// A drag carrying files that is over the window.
struct Drag {
    paths: Vec<PathBuf>,
    /// Current decision: `DROPEFFECT_COPY` (accepted) or `DROPEFFECT_NONE`.
    effect: DROPEFFECT,
}

#[windows::core::implement(IDropTarget)]
struct Handler {
    win: WindowId,
    /// Thread that created the target; the dispatcher and `drag` belong to it.
    thread: u32,
    drag: RefCell<Option<Drag>>,
}

impl Handler {
    fn new(win: WindowId) -> Handler {
        Handler {
            win,
            // SAFETY: GetCurrentThreadId has no preconditions.
            thread: unsafe { GetCurrentThreadId() },
            drag: RefCell::new(None),
        }
    }

    /// False if OLE ever calls in from another thread: the state is not shared.
    fn on_owner_thread(&self) -> bool {
        // SAFETY: GetCurrentThreadId has no preconditions.
        unsafe { GetCurrentThreadId() == self.thread }
    }

    fn client_point(&self, pt: &POINTL) -> (i32, i32) {
        self.win.screen_to_client(pt.x, pt.y)
    }
}

// Each method keeps the object alive (`to_object`) while the dispatcher runs: the
// handler may revoke the registration, releasing OLE's reference. No `RefCell`
// borrow is held across `dispatch`, so a re-entrant call cannot panic.
impl IDropTarget_Impl for Handler_Impl {
    fn DragEnter(
        &self,
        data: Option<&IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let _alive = self.to_object();
        // SAFETY: OLE passes a valid in/out effect pointer for the duration of the call.
        let allowed = unsafe { allowed_effects(effect) };
        let mut result = DROPEFFECT_NONE;
        if self.on_owner_thread() {
            if self.drag.take().is_some() {
                // A new drag without DragLeave (OLE should not do this): end the old one.
                dispatch(self.win, Event::DragLeave);
            }
            let paths = match data {
                Some(data) if allowed.contains(DROPEFFECT_COPY) => hdrop_paths(data),
                _ => None,
            };
            if let Some(paths) = paths {
                let (x, y) = self.client_point(pt);
                *self.drag.borrow_mut() = Some(Drag {
                    paths: paths.clone(),
                    effect: DROPEFFECT_NONE,
                });
                let answer = dispatch(self.win, Event::DragEnter { paths, x, y });
                if let Some(drag) = self.drag.borrow_mut().as_mut() {
                    if answer == Some(1) {
                        drag.effect = DROPEFFECT_COPY;
                        result = DROPEFFECT_COPY;
                    }
                }
            }
        }
        // SAFETY: the effect pointer from OLE is valid for the duration of the call.
        unsafe { set_effect(effect, result) };
        Ok(())
    }

    fn DragOver(
        &self,
        _keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let _alive = self.to_object();
        // SAFETY: OLE passes a valid in/out effect pointer for the duration of the call.
        let allowed = unsafe { allowed_effects(effect) };
        let mut result = DROPEFFECT_NONE;
        let active = self.on_owner_thread() && self.drag.borrow().is_some();
        if active {
            let (x, y) = self.client_point(pt);
            let answer = dispatch(self.win, Event::DragOver { x, y });
            if let Some(drag) = self.drag.borrow_mut().as_mut() {
                match answer {
                    Some(1) => drag.effect = DROPEFFECT_COPY,
                    Some(_) => drag.effect = DROPEFFECT_NONE,
                    None => {}
                }
                result = drag.effect;
            }
        }
        if !allowed.contains(result) {
            result = DROPEFFECT_NONE;
        }
        // SAFETY: the effect pointer from OLE is valid for the duration of the call.
        unsafe { set_effect(effect, result) };
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        let _alive = self.to_object();
        if self.on_owner_thread() && self.drag.take().is_some() {
            dispatch(self.win, Event::DragLeave);
        }
        Ok(())
    }

    fn Drop(
        &self,
        _data: Option<&IDataObject>,
        _keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        let _alive = self.to_object();
        // SAFETY: OLE passes a valid in/out effect pointer for the duration of the call.
        let allowed = unsafe { allowed_effects(effect) };
        let mut result = DROPEFFECT_NONE;
        let drag = if self.on_owner_thread() {
            self.drag.take()
        } else {
            None
        };
        if let Some(drag) = drag {
            if drag.effect == DROPEFFECT_COPY && allowed.contains(DROPEFFECT_COPY) {
                let (x, y) = self.client_point(pt);
                let paths = drag.paths;
                dispatch(self.win, Event::Drop { paths, x, y });
                result = DROPEFFECT_COPY;
            } else {
                // OLE only drops while accepted; still end the drag for the UI.
                dispatch(self.win, Event::DragLeave);
            }
        }
        // SAFETY: the effect pointer from OLE is valid for the duration of the call.
        unsafe { set_effect(effect, result) };
        Ok(())
    }
}

/// Effects the drag source allows (`*pdwEffect` on entry; none if NULL).
///
/// # Safety
///
/// `effect` must be NULL or valid for reads.
unsafe fn allowed_effects(effect: *const DROPEFFECT) -> DROPEFFECT {
    if effect.is_null() {
        DROPEFFECT_NONE
    } else {
        *effect
    }
}

/// Reports the chosen effect (`*pdwEffect` on exit).
///
/// # Safety
///
/// `effect` must be NULL or valid for writes.
unsafe fn set_effect(effect: *mut DROPEFFECT, value: DROPEFFECT) {
    if !effect.is_null() {
        *effect = value;
    }
}

/// Paths of the `CF_HDROP` data in `data`; `None` if there is none or it is empty.
fn hdrop_paths(data: &IDataObject) -> Option<Vec<PathBuf>> {
    let format = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    // SAFETY: `format` is a valid FORMATETC for the duration of the call.
    let mut medium = unsafe { data.GetData(&format) }.ok()?;
    let bytes = if medium.tymed == TYMED_HGLOBAL.0 as u32 {
        // SAFETY: `tymed` says the union holds an HGLOBAL, valid until released below.
        unsafe { read_hglobal(medium.u.hGlobal) }
    } else {
        None
    };
    // SAFETY: `medium` was filled by GetData and is released exactly once.
    unsafe { ReleaseStgMedium(&mut medium) };
    let paths = decode_hdrop(&bytes?);
    (!paths.is_empty()).then_some(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::clipboard::{alloc_global, encode_hdrop};
    use crate::sys::window::{clear_dispatcher, set_dispatcher};
    use std::cell::Cell;
    use std::mem::ManuallyDrop;
    use std::rc::Rc;
    use windows::core::HRESULT;
    use windows::Win32::Foundation::{BOOL, DV_E_FORMATETC, E_NOTIMPL, OLE_E_ADVISENOTSUPPORTED};
    use windows::Win32::System::Com::{
        IAdviseSink, IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0,
    };
    use windows::Win32::System::Ole::{DROPEFFECT_LINK, DROPEFFECT_MOVE};

    /// Minimal data object: serves an optional `CF_HDROP` block.
    #[windows::core::implement(IDataObject)]
    struct FakeData(Option<Vec<u8>>);

    impl IDataObject_Impl for FakeData_Impl {
        fn GetData(&self, f: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
            // SAFETY: callers pass a valid FORMATETC.
            let f = unsafe { &*f };
            match &self.0 {
                Some(block)
                    if f.cfFormat == CF_HDROP.0 && f.tymed & TYMED_HGLOBAL.0 as u32 != 0 =>
                {
                    let mem = alloc_global(block).map_err(|_| E_NOTIMPL)?;
                    Ok(STGMEDIUM {
                        tymed: TYMED_HGLOBAL.0 as u32,
                        u: STGMEDIUM_0 { hGlobal: mem },
                        pUnkForRelease: ManuallyDrop::new(None),
                    })
                }
                _ => Err(DV_E_FORMATETC.into()),
            }
        }
        fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn QueryGetData(&self, _: *const FORMATETC) -> HRESULT {
            E_NOTIMPL
        }
        fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, _: *mut FORMATETC) -> HRESULT {
            E_NOTIMPL
        }
        fn SetData(
            &self,
            _: *const FORMATETC,
            _: *const STGMEDIUM,
            _: BOOL,
        ) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn EnumFormatEtc(&self, _: u32) -> windows::core::Result<IEnumFORMATETC> {
            Err(E_NOTIMPL.into())
        }
        fn DAdvise(
            &self,
            _: *const FORMATETC,
            _: u32,
            _: Option<&IAdviseSink>,
        ) -> windows::core::Result<u32> {
            Err(OLE_E_ADVISENOTSUPPORTED.into())
        }
        fn DUnadvise(&self, _: u32) -> windows::core::Result<()> {
            Err(OLE_E_ADVISENOTSUPPORTED.into())
        }
        fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
            Err(OLE_E_ADVISENOTSUPPORTED.into())
        }
    }

    /// Thread-local test dispatcher: records events, answers with `answer`.
    struct Recorder {
        log: Rc<RefCell<Vec<String>>>,
        paths: Rc<RefCell<Vec<Vec<PathBuf>>>>,
        answer: Rc<Cell<Option<isize>>>,
    }

    impl Recorder {
        fn install() -> Recorder {
            let r = Recorder {
                log: Rc::default(),
                paths: Rc::default(),
                answer: Rc::default(),
            };
            let (log, paths, answer) = (r.log.clone(), r.paths.clone(), r.answer.clone());
            set_dispatcher(Box::new(move |_, ev| {
                let name = format!("{ev:?}");
                log.borrow_mut()
                    .push(name.split('(').next().unwrap_or("").to_string());
                if let Event::DragEnter { paths: p, .. } | Event::Drop { paths: p, .. } = ev {
                    paths.borrow_mut().push(p);
                }
                answer.get()
            }));
            r
        }

        fn take_log(&self) -> Vec<String> {
            std::mem::take(&mut *self.log.borrow_mut())
        }
    }

    impl Drop for Recorder {
        fn drop(&mut self) {
            clear_dispatcher();
        }
    }

    const ALL: DROPEFFECT = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0 | DROPEFFECT_LINK.0);
    const PT: POINTL = POINTL { x: 10, y: 20 };
    const KEYS: MODIFIERKEYS_FLAGS = MODIFIERKEYS_FLAGS(0);

    fn files() -> Vec<PathBuf> {
        vec![
            PathBuf::from(r"C:\Music\a.flac"),
            PathBuf::from(r"C:\Music\Albüm"),
        ]
    }

    fn data(with_files: bool) -> IDataObject {
        FakeData(with_files.then(|| encode_hdrop(&files()))).into()
    }

    // The target is created for a NULL window: no window, OLE registration or
    // clipboard is involved; the methods are called directly like OLE would.
    fn target() -> IDropTarget {
        Handler::new(WindowId::NULL).into()
    }

    fn enter(t: &IDropTarget, d: &IDataObject, allowed: DROPEFFECT) -> DROPEFFECT {
        let mut e = allowed;
        // SAFETY: direct call with valid arguments, as OLE would make it.
        unsafe { t.DragEnter(d, KEYS, PT, &mut e).unwrap() };
        e
    }

    fn over(t: &IDropTarget) -> DROPEFFECT {
        let mut e = ALL;
        // SAFETY: direct call with valid arguments, as OLE would make it.
        unsafe { t.DragOver(KEYS, PT, &mut e).unwrap() };
        e
    }

    fn drop_on(t: &IDropTarget, d: &IDataObject) -> DROPEFFECT {
        let mut e = ALL;
        // SAFETY: direct call with valid arguments, as OLE would make it.
        unsafe { t.Drop(d, KEYS, PT, &mut e).unwrap() };
        e
    }

    fn leave(t: &IDropTarget) {
        // SAFETY: direct call with valid arguments, as OLE would make it.
        unsafe { t.DragLeave().unwrap() };
    }

    #[test]
    fn accepted_drag_reports_files_and_copies() {
        let rec = Recorder::install();
        let (t, d) = (target(), data(true));
        rec.answer.set(Some(1));
        assert_eq!(enter(&t, &d, ALL), DROPEFFECT_COPY);
        // DragOver: None keeps the decision, Some(0) refuses, Some(1) accepts again.
        rec.answer.set(None);
        assert_eq!(over(&t), DROPEFFECT_COPY);
        rec.answer.set(Some(0));
        assert_eq!(over(&t), DROPEFFECT_NONE);
        rec.answer.set(Some(1));
        assert_eq!(over(&t), DROPEFFECT_COPY);
        assert_eq!(drop_on(&t, &d), DROPEFFECT_COPY);
        assert_eq!(
            rec.take_log(),
            ["DragEnter", "DragOver", "DragOver", "DragOver", "Drop"]
        );
        assert_eq!(*rec.paths.borrow(), vec![files(), files()]);
        // The drag is over: nothing more is reported.
        leave(&t);
        assert_eq!(over(&t), DROPEFFECT_NONE);
        assert!(rec.take_log().is_empty());
    }

    #[test]
    fn refused_drag_still_tracks_and_leaves() {
        let rec = Recorder::install();
        let (t, d) = (target(), data(true));
        rec.answer.set(None);
        assert_eq!(enter(&t, &d, ALL), DROPEFFECT_NONE);
        assert_eq!(over(&t), DROPEFFECT_NONE);
        rec.answer.set(Some(1));
        assert_eq!(over(&t), DROPEFFECT_COPY);
        leave(&t);
        assert_eq!(
            rec.take_log(),
            ["DragEnter", "DragOver", "DragOver", "DragLeave"]
        );
        // A drop while refused (OLE would not do this) ends the drag with DragLeave.
        rec.answer.set(Some(0));
        assert_eq!(enter(&t, &d, ALL), DROPEFFECT_NONE);
        assert_eq!(drop_on(&t, &d), DROPEFFECT_NONE);
        assert_eq!(rec.take_log(), ["DragEnter", "DragLeave"]);
    }

    #[test]
    fn data_without_files_is_ignored() {
        let rec = Recorder::install();
        rec.answer.set(Some(1));
        let (t, d) = (target(), data(false));
        assert_eq!(enter(&t, &d, ALL), DROPEFFECT_NONE);
        assert_eq!(over(&t), DROPEFFECT_NONE);
        assert_eq!(drop_on(&t, &d), DROPEFFECT_NONE);
        leave(&t);
        // An empty file list counts as no files.
        let empty: IDataObject = FakeData(Some(encode_hdrop(&[]))).into();
        assert_eq!(enter(&t, &empty, ALL), DROPEFFECT_NONE);
        assert!(rec.take_log().is_empty());
    }

    #[test]
    fn repeated_enter_ends_the_previous_drag() {
        let rec = Recorder::install();
        rec.answer.set(Some(1));
        let (t, d) = (target(), data(true));
        assert_eq!(enter(&t, &d, ALL), DROPEFFECT_COPY);
        assert_eq!(enter(&t, &d, ALL), DROPEFFECT_COPY);
        // A second enter without files still closes the open drag.
        assert_eq!(enter(&t, &data(false), ALL), DROPEFFECT_NONE);
        leave(&t);
        assert_eq!(
            rec.take_log(),
            ["DragEnter", "DragLeave", "DragEnter", "DragLeave"]
        );
    }

    #[test]
    fn source_without_copy_is_refused() {
        let rec = Recorder::install();
        rec.answer.set(Some(1));
        let (t, d) = (target(), data(true));
        // E.g. the Recycle Bin only offers MOVE; never claim an effect it did not allow.
        assert_eq!(enter(&t, &d, DROPEFFECT_MOVE), DROPEFFECT_NONE);
        assert!(rec.take_log().is_empty());
    }

    #[test]
    fn event_debug_is_compact() {
        let ev = Event::DragEnter {
            paths: files(),
            x: 1,
            y: 2,
        };
        assert_eq!(format!("{ev:?}"), "DragEnter(2 paths, 1,2)");
        assert_eq!(
            format!("{:?}", Event::DragOver { x: 3, y: 4 }),
            "DragOver(3,4)"
        );
        assert_eq!(format!("{:?}", Event::DragLeave), "DragLeave");
        let ev = Event::Drop {
            paths: vec![],
            x: 5,
            y: 6,
        };
        assert_eq!(format!("{ev:?}"), "Drop(0 paths, 5,6)");
    }
}
