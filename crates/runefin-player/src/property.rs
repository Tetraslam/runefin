use std::ffi::{CStr, CString};
use std::mem::MaybeUninit;

use serde_json::Value;

use crate::ffi;

struct Property(ffi::mpv_node);

impl Drop for Property {
    fn drop(&mut self) {
        // Only successful MPV_FORMAT_NODE reads transfer ownership to us.
        unsafe { ffi::mpv_free_node_contents(&mut self.0) };
    }
}

pub(super) fn mpv_get_json(mpv: *mut ffi::mpv_handle, prop: &str) -> Option<Value> {
    let name = CString::new(prop).ok()?;
    let mut node = MaybeUninit::<ffi::mpv_node>::uninit();
    let rc = unsafe {
        ffi::mpv_get_property(
            mpv,
            name.as_ptr(),
            ffi::MPV_FORMAT_NODE,
            node.as_mut_ptr().cast(),
        )
    };
    if rc < 0 {
        return serde_json::from_str(&crate::mpv_get_str(mpv, prop)).ok();
    }
    let property = Property(unsafe { node.assume_init() });
    match decode(&property.0, 0)? {
        Value::String(raw) => serde_json::from_str(&raw).ok(),
        value => Some(value),
    }
}

// Only called for a live, libmpv-owned tree. Copy strings before freeing its
// root; never free nested nodes separately or assume a stringified OSD format.
fn decode(node: &ffi::mpv_node, depth: usize) -> Option<Value> {
    if depth > 32 {
        return None;
    }
    unsafe {
        match node.format {
            ffi::MPV_FORMAT_STRING => Some(Value::String(
                CStr::from_ptr(node.u.string).to_string_lossy().into_owned(),
            )),
            ffi::MPV_FORMAT_FLAG => Some(Value::Bool(node.u.flag != 0)),
            ffi::MPV_FORMAT_INT64 => Some(node.u.int64.into()),
            ffi::MPV_FORMAT_DOUBLE => Some(node.u.double_.into()),
            ffi::MPV_FORMAT_NODE_ARRAY | ffi::MPV_FORMAT_NODE_MAP => {
                let list = node.u.list.as_ref()?;
                let len = usize::try_from(list.num).ok()?;
                let values = (0..len).map(|i| decode(&*list.values.add(i), depth + 1));
                if node.format == ffi::MPV_FORMAT_NODE_ARRAY {
                    return Some(Value::Array(values.collect::<Option<_>>()?));
                }
                let mut map = serde_json::Map::new();
                for (i, value) in values.enumerate() {
                    let key = CStr::from_ptr(*list.keys.add(i)).to_str().ok()?;
                    map.insert(key.to_owned(), value?);
                }
                Some(Value::Object(map))
            }
            _ => Some(Value::Null),
        }
    }
}
