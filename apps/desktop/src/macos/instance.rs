use std::{
    fs::{DirBuilder, File, TryLockError},
    os::unix::fs::DirBuilderExt,
};
pub(crate) fn wake_for_consent() {
    unsafe extern "C" { fn gdesk_menu_wake_for_consent(); }
    unsafe { gdesk_menu_wake_for_consent() };
}

pub fn acquire(_: bool) -> anyhow::Result<Option<File>> {
    let home = crate::identity::home();
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&home)?;
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(home.join("instance.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}
