struct Raw;

impl nak_sdk::IntoStyle for &Raw {
    fn into_style<S: nak_ui::ElementSink>(self, _: &mut nak_ui::Ui<S>) -> nak_sdk::Style {
        nak_sdk::Style::new()
    }
}
