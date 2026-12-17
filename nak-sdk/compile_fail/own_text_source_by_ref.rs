struct Raw;

impl nak_sdk::TextSource for &Raw {
    fn write_into<S: nak_ui::TextSink>(self, _: &mut S, _: &mut nak_abi::element::UiElement) -> bool {
        true
    }
}
