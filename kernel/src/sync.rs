//! Interrupt-safe spin lock used on the single bootstrap CPU.

use core::{
    arch::asm,
    cell::UnsafeCell,
    ops::{Deref, DerefMut},
    sync::atomic::{AtomicBool, Ordering},
};

const IF: u64 = 1 << 9;

pub struct IrqLock<T> {
    locked: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: Access to `value` is serialized by the lock, and lock holders run
// with interrupts disabled so a timer tick cannot re-enter the critical section.
unsafe impl<T: Send> Sync for IrqLock<T> {}
unsafe impl<T: Send> Send for IrqLock<T> {}

impl<T> IrqLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    pub fn lock(&self) -> IrqGuard<'_, T> {
        let flags: u64;
        // SAFETY: Saving RFLAGS and clearing IF is valid in ring 0.
        unsafe {
            asm!("pushfq", "pop {flags}", flags = out(reg) flags, options(preserves_flags));
            asm!("cli", options(nomem, nostack));
        }
        while self.locked.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
        IrqGuard { lock: self, flags }
    }
}

pub struct IrqGuard<'a, T> {
    lock: &'a IrqLock<T>,
    flags: u64,
}

impl<T> Deref for IrqGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: The guard proves exclusive access for its lifetime.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for IrqGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: The guard proves exclusive access for its lifetime.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for IrqGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.flags & IF != 0 {
            // SAFETY: Restore the interrupt state captured by `lock`.
            unsafe { asm!("sti", options(nomem, nostack)) };
        }
    }
}

/// Serializes console output between preemptible kernel threads.
pub static SERIAL_LOCK: IrqLock<()> = IrqLock::new(());
