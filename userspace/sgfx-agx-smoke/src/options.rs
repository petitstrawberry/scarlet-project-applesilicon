pub struct Options {
    pub clear: bool,
    pub sweep: bool,
    pub draw: bool,
    pub present: bool,
    pub present_clear: bool,
    pub device: String,
    pub directory: String,
}
impl Options {
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut result = Self {
            clear: false,
            sweep: false,
            draw: false,
            present: false,
            present_clear: false,
            device: "/dev/gpu0".into(),
            directory: "/lib/sgfx".into(),
        };
        let mut positional = 0;
        for arg in args {
            if arg == "--clear" && !result.clear {
                result.clear = true;
            } else if arg == "--sweep" && !result.sweep {
                result.sweep = true;
            } else if arg == "--draw" && !result.draw {
                result.draw = true;
            } else if arg == "--present" && !result.present {
                result.present = true;
            } else if arg == "--present-clear" && !result.present_clear {
                result.present_clear = true;
            } else if arg.starts_with('-') || positional == 2 {
                return Err(
                    "usage: sgfx-agx-smoke [--clear] [--sweep] [--draw] [--present] [--present-clear] [/dev/gpu0] [/lib/sgfx]".into(),
                );
            } else {
                match positional {
                    0 => result.device = arg,
                    _ => result.directory = arg,
                }
                positional += 1;
            }
        }
        result.draw |= result.present;
        Ok(result)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn parse(args: &[&str]) -> Result<Options, String> {
        Options::parse(args.iter().map(|s| (*s).into()))
    }
    #[test]
    fn transfer_stays_default_and_clear_is_explicit() {
        let default = parse(&[]).unwrap();
        assert!(!default.clear);
        assert!(!default.sweep);
        assert_eq!(default.device, "/dev/gpu0");
        assert_eq!(default.directory, "/lib/sgfx");
        let custom = parse(&["/dev/gpu1", "--clear", "/custom"]).unwrap();
        assert!(custom.clear);
        assert_eq!(custom.device, "/dev/gpu1");
        assert_eq!(custom.directory, "/custom");
        assert!(parse(&["--clear", "--clear"]).is_err());
        assert!(parse(&["--fake"]).is_err());
        assert!(parse(&["a", "b", "c"]).is_err());
    }
    #[test]
    fn sweep_is_explicit_and_can_combine_with_clear() {
        assert!(parse(&["--sweep"]).unwrap().sweep);
        let both = parse(&["--clear", "--sweep"]).unwrap();
        assert!(both.sweep && both.clear);
        assert!(parse(&["--sweep", "--sweep"]).is_err());
    }
    #[test]
    fn present_clear_never_enables_or_claims_programmable_draw() {
        let clear = parse(&["--present-clear"]).unwrap();
        assert!(clear.present_clear);
        assert!(!clear.draw && !clear.present);
        let draw = parse(&["--present"]).unwrap();
        assert!(draw.present && draw.draw && !draw.present_clear);
        let both = parse(&["--present-clear", "--present"]).unwrap();
        assert!(both.present_clear && both.present && both.draw);
        assert!(parse(&["--present-clear", "--present-clear"]).is_err());
        assert!(parse(&["--draw", "--draw"]).is_err());
    }
}
