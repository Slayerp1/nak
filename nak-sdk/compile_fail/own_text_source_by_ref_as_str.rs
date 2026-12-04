struct Raw;

impl AsRef<str> for Raw {
    fn as_ref(&self) -> &str {
        ""
    }
}

impl nak_sdk::TextSource for &Raw {
    fn write_into<S: nak_ui::ElementSink>(self, _: &mut S, _: &mut nak_abi::element::UiElement) -> bool {
        true
    }
}
