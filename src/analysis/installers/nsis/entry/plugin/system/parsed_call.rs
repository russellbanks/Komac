#[expect(unused)]
pub struct ParsedCall<'a> {
    module: &'a str,
    function: &'a str,
    param_types: Vec<&'a str>,
    return_type: &'a str,
    arguments: Vec<&'a str>,
    return_register: &'a str,
}

impl<'a> ParsedCall<'a> {
    /// Parses a NSIS system call.
    ///
    /// Returns `None` if in an invalid format.
    pub fn parse(input: &'a str) -> Option<Self> {
        let (module, rest) = input.split_once("::")?;

        let (function, rest) = rest.split_once('(')?;

        let (raw_types, rest) = rest.split_once(')')?;

        let param_types = raw_types
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>();

        let rest = rest.trim_start();
        let type_end = rest
            .find(|c: char| c.is_whitespace() || c == '(' || c == '.')
            .unwrap_or(rest.len());

        let return_type = &rest[..type_end];
        let rest = rest[type_end..].trim_start();

        // Arguments can be specified with the parameter types instead of separately
        let (arguments, after_args) = if let Some(rest) = rest.strip_prefix('(') {
            let close = rest.rfind(')')?;
            let arguments = rest[..close]
                .split(',')
                .map(|arg| arg.trim().trim_matches('"'))
                .collect();
            (arguments, &rest[close + 1..])
        } else {
            (Vec::new(), rest)
        };

        let return_register = after_args.trim_start().trim_start_matches('.').trim();

        Some(Self {
            module,
            function,
            param_types,
            return_type,
            arguments,
            return_register,
        })
    }

    /// Returns the call's module.
    ///
    /// For example, `Kernel32::SetEnvironmentVariable(t, t)i ("foo", "bar").r0` would return
    /// `Kernel32`.
    #[inline]
    pub const fn module(&self) -> &str {
        self.module
    }

    /// Returns the call's function
    ///
    /// For example, `Kernel32::SetEnvironmentVariable(t, t)i ("foo", "bar").r0` would return
    /// `SetEnvironmentVariable`.
    #[inline]
    pub const fn function(&self) -> &str {
        self.function
    }

    /// Returns the call's arguments.
    ///
    /// For example, `Kernel32::SetEnvironmentVariable(t, t)i ("foo", "bar").r0` would return
    /// `["foo", "bar"]`.
    #[inline]
    pub const fn arguments(&self) -> &[&str] {
        self.arguments.as_slice()
    }

    /// Returns `true` if the parameter at `index` is an output that is pushed to the stack.
    ///
    /// For example, `Kernel32::IsWow64Process(p -1, *i.s)` would return `true` for `1`.
    pub fn is_stack_output(&self, index: usize) -> bool {
        self.param_types
            .get(index)
            .is_some_and(|param| param.starts_with('*') && param.ends_with('s'))
    }
}
