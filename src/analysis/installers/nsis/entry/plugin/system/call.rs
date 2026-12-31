use super::ParsedCall;

pub trait Call {
    /// Mocks a function, returning the output that it pushes to the stack.
    fn call(&mut self, call: &ParsedCall) -> Option<&'static str>;
}
