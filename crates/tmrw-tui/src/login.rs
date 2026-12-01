//! `/login` and `/logout`: what the screen asks of the host that holds the logins. A login is in
//! two steps: the URL to open, then the code the browser shows, which the user pastes in the
//! input; the host tells the outcome as a notice when the exchange is over.

pub trait Login: Send + Sync {
    /// Starts a login: the URL to open, or why there is none.
    ///
    /// # Errors
    /// A message for the user: this way of logging in is not allowed, or cannot start.
    fn begin(&self) -> Result<String, String>;

    /// Ends the login begun last with the code the user pasted. The host reports the outcome.
    fn finish(&self, code: String);

    /// Forgets the login; what was done, for the user.
    ///
    /// # Errors
    /// A message for the user: the login cannot be removed.
    fn logout(&self) -> Result<String, String>;
}

impl std::fmt::Debug for dyn Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Login")
    }
}
