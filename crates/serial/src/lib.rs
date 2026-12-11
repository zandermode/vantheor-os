#![no_std]

use core::{arch::asm, fmt};

/// Polled legacy 16550 UART, used during single-core boot.
pub struct SerialPort {
    base: u16,
}

impl SerialPort {
    /// # Safety
    /// The caller must be able to perform x86 port I/O and have exclusive access to COM1.
    pub const unsafe fn com1() -> Self {
        Self { base: 0x3f8 }
    }

    pub fn init(&mut self) {
        self.write_register(1, 0x00); // Disable UART interrupts.
        self.write_register(3, 0x80); // Access the baud-rate divisor.
        self.write_register(0, 0x01); // 115200 baud with the standard input clock.
        self.write_register(1, 0x00);
        self.write_register(3, 0x03); // 8 data bits, no parity, 1 stop bit.
        self.write_register(2, 0xc7); // Enable and clear FIFOs.
        self.write_register(4, 0x03); // Assert DTR and RTS.
    }

    fn write_register(&self, register: u16, value: u8) {
        // SAFETY: Construction requires usable, exclusively owned COM1 I/O ports.
        unsafe {
            asm!("out dx, al", in("dx") self.base + register, in("al") value,
                options(nomem, nostack, preserves_flags));
        }
    }

    fn line_status(&self) -> u8 {
        let status;
        // SAFETY: Construction requires usable, exclusively owned COM1 I/O ports.
        unsafe {
            asm!("in al, dx", in("dx") self.base + 5, out("al") status,
                options(nomem, nostack, preserves_flags));
        }
        status
    }

    fn write_byte(&self, byte: u8) -> fmt::Result {
        for _ in 0..100_000 {
            let status = self.line_status();
            if status == 0xff {
                break;
            }
            if status & (1 << 5) != 0 {
                self.write_register(0, byte);
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(fmt::Error)
    }
}

impl fmt::Write for SerialPort {
    fn write_str(&mut self, message: &str) -> fmt::Result {
        for byte in message.bytes() {
            if byte == b'\n' {
                self.write_byte(b'\r')?;
            }
            self.write_byte(byte)?;
        }
        Ok(())
    }
}
