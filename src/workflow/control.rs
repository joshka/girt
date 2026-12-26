//! Cancellation and deadlines shared by the workflow transfers.

use std::io::{Read, Write};

use super::TransferError;
use crate::fetch::FetchWorkflowError;
use crate::transport::{ConnectError, Connection, TransportControl};

/// Fails once the caller has cancelled or the deadline has passed.
pub(crate) fn check(control: TransportControl<'_>) -> Result<(), TransferError> {
    control
        .check()
        .map_err(|error| TransferError::Fetch(Box::new(FetchWorkflowError::Transfer(error.into()))))
}

/// An application's connection that stops between reads and writes once interrupted.
pub(super) struct Controlled<'a> {
    connection: Box<dyn Connection>,
    control: TransportControl<'a>,
    /// The service closed the stream or a call on it failed.
    closed: bool,
}

impl<'a> Controlled<'a> {
    pub(super) fn new(connection: Box<dyn Connection>, control: TransportControl<'a>) -> Self {
        Self {
            connection,
            control,
            closed: false,
        }
    }

    /// Ends the connection after an exchange that `succeeded` or not.
    ///
    /// A service whose response girt stopped reading may be blocked writing the rest, so waiting
    /// for it could hang. Unless the exchange succeeded or the service closed the connection
    /// itself, dropping the connection stops it instead. So does an interruption that arrives
    /// after a complete exchange.
    pub(super) fn finish(self, succeeded: bool) -> Result<(), ConnectError> {
        if !(succeeded || self.closed) || self.control.check().is_err() {
            return Ok(());
        }
        self.connection.finish()
    }

    /// Notes a failed call, which means the service's side is gone.
    fn note<T>(&mut self, result: std::io::Result<T>) -> std::io::Result<T> {
        if let Err(error) = &result {
            self.closed |= error.kind() != std::io::ErrorKind::Interrupted;
        }
        result
    }
}

impl Read for Controlled<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.control.check()?;
        let result = self.connection.read(buffer);
        self.closed |= !buffer.is_empty() && matches!(result, Ok(0));
        self.note(result)
    }
}

impl Write for Controlled<'_> {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.control.check()?;
        let result = self.connection.write(buffer);
        self.note(result)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.control.check()?;
        let result = self.connection.flush();
        self.note(result)
    }
}

impl Connection for Controlled<'_> {
    fn close_write(&mut self) -> std::io::Result<()> {
        self.control.check()?;
        let result = self.connection.close_write();
        self.note(result)
    }
}
