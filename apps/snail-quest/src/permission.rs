//! Permissions asked for the first time they are needed, never at startup, and
//! the volume buttons: both are questions for the Java activity.

/// What the app may ask the wearer for.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Permission {
    /// `com.oculus.permission.USE_SCENE`: the depth sensor, for the wireframe
    /// room.
    Scene,
}

#[cfg(target_os = "android")]
pub(crate) use device::{granted, install, volume_pressed};

/// Host builds have no permission to ask for.
#[cfg(not(target_os = "android"))]
pub(crate) fn granted(_permission: Permission, _wanted: bool) -> bool {
    true
}

/// Host builds have no volume buttons.
#[cfg(not(target_os = "android"))]
pub(crate) fn volume_pressed() -> bool {
    false
}

#[cfg(target_os = "android")]
mod device {
    use std::ffi::{c_void, CStr};
    use std::ptr;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use jni_sys::{jobject, JNIEnv, JavaVM, JNI_EDETACHED, JNI_OK, JNI_VERSION_1_6};

    use super::Permission;

    /// How often an ungranted permission is checked again.
    const RECHECK: Duration = Duration::from_secs(1);

    struct State {
        vm: *mut JavaVM,
        activity: jobject,
        /// One of each per [`Permission`].
        granted: [bool; 1],
        requested: [bool; 1],
        checked_at: [Option<Instant>; 1],
        warned: bool,
    }

    // SAFETY: `vm` is the process `JavaVM*` and `activity` a global reference;
    // every use attaches the calling thread first.
    unsafe impl Send for State {}

    static STATE: Mutex<Option<State>> = Mutex::new(None);

    /// # Safety
    ///
    /// `vm` must be the process `JavaVM*` and `activity` a global reference
    /// to the running activity, alive for the whole process.
    pub(crate) unsafe fn install(vm: *mut c_void, activity: *mut c_void) {
        if let Ok(mut state) = STATE.lock() {
            *state = Some(State {
                vm: vm.cast(),
                activity: activity.cast(),
                granted: [false; 1],
                requested: [false; 1],
                checked_at: [None; 1],
                warned: false,
            });
        }
    }

    /// Whether `permission` is given. While `wanted` and not granted, checks
    /// at most once a second and shows the system prompt once.
    pub(crate) fn granted(permission: Permission, wanted: bool) -> bool {
        let at = permission as usize;
        let Ok(mut guard) = STATE.try_lock() else {
            return false;
        };
        let Some(state) = guard.as_mut() else {
            return false;
        };
        if state.granted[at] || !wanted {
            return state.granted[at];
        }
        let now = Instant::now();
        if state.checked_at[at].is_some_and(|at| now.duration_since(at) < RECHECK) {
            return false;
        }
        state.checked_at[at] = Some(now);
        match state.poll(permission) {
            Ok(granted) => {
                if granted {
                    log::info!("{permission:?} permission granted");
                }
                state.granted[at] = granted;
            }
            Err(error) => {
                if !state.warned {
                    state.warned = true;
                    log::warn!("{permission:?} permission check failed: {error}");
                }
            }
        }
        state.granted[at]
    }

    /// Whether the volume of the headset changed since the last call. An app
    /// is not told of the buttons themselves.
    pub(crate) fn volume_pressed() -> bool {
        let Ok(guard) = STATE.try_lock() else {
            return false;
        };
        let Some(state) = guard.as_ref() else {
            return false;
        };
        // SAFETY: `env` belongs to this thread and `activity` is a global
        // reference to the activity.
        let pressed = state
            .env()
            .and_then(|env| unsafe { call(env, state.activity, c"takeVolumeChanged", c"()Z") });
        pressed.unwrap_or_else(|error| {
            log::warn!("volume check failed: {error}");
            false
        })
    }

    impl State {
        fn poll(&mut self, permission: Permission) -> Result<bool, &'static str> {
            let env = self.env()?;
            let (check, request) = match permission {
                Permission::Scene => (c"scenePermissionGranted", c"requestScenePermission"),
            };
            // SAFETY: `env` belongs to this thread and `activity` is a global
            // reference to the activity.
            unsafe {
                if call(env, self.activity, check, c"()Z")? {
                    return Ok(true);
                }
                if !self.requested[permission as usize] {
                    self.requested[permission as usize] = true;
                    call(env, self.activity, request, c"()Z")?;
                }
            }
            Ok(false)
        }

        fn env(&self) -> Result<*mut JNIEnv, &'static str> {
            if self.vm.is_null() || self.activity.is_null() {
                return Err("no JavaVM or activity");
            }
            let mut env: *mut c_void = ptr::null_mut();
            // SAFETY: `vm` is the process VM; out pointers are valid. A daemon
            // attachment needs no detach.
            unsafe {
                let invoke = &**self.vm;
                let get_env = invoke.GetEnv.ok_or("GetEnv missing")?;
                match get_env(self.vm, &mut env, JNI_VERSION_1_6) {
                    JNI_OK if !env.is_null() => return Ok(env.cast()),
                    JNI_EDETACHED => {}
                    _ => return Err("GetEnv failed"),
                }
                let attach = invoke
                    .AttachCurrentThreadAsDaemon
                    .ok_or("AttachCurrentThreadAsDaemon missing")?;
                if attach(self.vm, &mut env, ptr::null_mut()) != JNI_OK || env.is_null() {
                    return Err("AttachCurrentThreadAsDaemon failed");
                }
            }
            Ok(env.cast())
        }
    }

    /// Calls a `()Z` method of the activity.
    ///
    /// # Safety
    ///
    /// `env` must be the JNI environment of the calling thread.
    unsafe fn call(
        env: *mut JNIEnv,
        activity: jobject,
        name: &CStr,
        signature: &CStr,
    ) -> Result<bool, &'static str> {
        let jni = unsafe { &**env };
        let get_class = jni.GetObjectClass.ok_or("GetObjectClass missing")?;
        let get_method = jni.GetMethodID.ok_or("GetMethodID missing")?;
        let call_bool = jni.CallBooleanMethodA.ok_or("CallBooleanMethodA missing")?;
        let delete_local = jni.DeleteLocalRef.ok_or("DeleteLocalRef missing")?;
        let class = unsafe { get_class(env, activity) };
        unsafe { check(env)? };
        if class.is_null() {
            return Err("GetObjectClass returned null");
        }
        let method = unsafe { get_method(env, class, name.as_ptr(), signature.as_ptr()) };
        unsafe { delete_local(env, class) };
        unsafe { check(env)? };
        if method.is_null() {
            return Err("method not found");
        }
        let result = unsafe { call_bool(env, activity, method, ptr::null()) };
        unsafe { check(env)? };
        Ok(result != 0)
    }

    /// Clears a pending Java exception and reports it.
    unsafe fn check(env: *mut JNIEnv) -> Result<(), &'static str> {
        let jni = unsafe { &**env };
        let occurred = jni.ExceptionCheck.ok_or("ExceptionCheck missing")?;
        if unsafe { occurred(env) } != 0 {
            if let Some(clear) = jni.ExceptionClear {
                unsafe { clear(env) };
            }
            return Err("Java exception");
        }
        Ok(())
    }
}
