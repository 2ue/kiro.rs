//! JSON Pointer 定点改写，不限制协议字段。

use serde_json::Value;

use crate::common::contracts::body_patch::{BodyPatch, PatchOp};

pub(crate) fn apply_patch(value: &mut Value, patch: &BodyPatch) {
    let Some((parent, key)) = patch.pointer.rsplit_once('/') else {
        return;
    };
    let key = key.replace("~1", "/").replace("~0", "~");
    let Some(target) = value.pointer_mut(parent) else {
        return;
    };
    match (target, &patch.op) {
        (Value::Object(object), PatchOp::Set(new)) => {
            object.insert(key, new.clone());
        }
        (Value::Object(object), PatchOp::Remove) => {
            object.shift_remove(&key);
        }
        (Value::Array(array), op) => {
            if let Ok(index) = key.parse::<usize>() {
                match op {
                    PatchOp::Set(new) if index < array.len() => array[index] = new.clone(),
                    PatchOp::Set(new) if index == array.len() => array.push(new.clone()),
                    PatchOp::Remove if index < array.len() => {
                        array.remove(index);
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}
