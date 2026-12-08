//! Client-driven credit window for the PTY stream.

/// Number of bytes the client has not ACKed yet.
#[derive(Debug)]
pub struct CreditWindow {
    window: u32,
    in_flight: u32,
}

impl CreditWindow {
    pub fn new(window: u32) -> Self {
        Self {
            window,
            in_flight: 0,
        }
    }

    pub fn available(&self) -> u32 {
        self.window.saturating_sub(self.in_flight)
    }

    pub fn on_send(&mut self, n: usize) {
        self.in_flight = self.in_flight.saturating_add(n as u32);
    }

    pub fn on_ack(&mut self, n: u32) {
        self.in_flight = self.in_flight.saturating_sub(n);
    }

    pub fn reset(&mut self) {
        self.in_flight = 0;
    }

    pub fn window(&self) -> u32 {
        self.window
    }

    pub fn in_flight(&self) -> u32 {
        self.in_flight
    }
}

#[cfg(test)]
mod tests {
    use super::CreditWindow;

    #[test]
    fn credits_track_send_and_ack() {
        let mut window = CreditWindow::new(100);
        assert_eq!(window.available(), 100);
        window.on_send(60);
        assert_eq!(window.available(), 40);
        assert_eq!(window.in_flight(), 60);
        window.on_ack(25);
        assert_eq!(window.available(), 65);
        window.on_ack(1000);
        assert_eq!(window.available(), 100);
        window.on_send(50);
        window.reset();
        assert_eq!(window.in_flight(), 0);
        assert_eq!(window.available(), window.window());
    }
}
