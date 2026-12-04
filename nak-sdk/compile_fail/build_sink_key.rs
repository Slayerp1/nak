fn reach_sink(ui: &mut nak_sdk::Ui) {
    let _ = ui.sink_mut(nak_sdk::SinkKey(()));
}
