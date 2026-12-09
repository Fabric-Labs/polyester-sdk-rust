use polyester::catalogs::QuantityInput;

// `QuantityInput` is non-exhaustive: a later input type is not a breaking
// change, so a match outside the crate needs a wildcard arm.
fn kind(qty: QuantityInput<'_>) -> &'static str {
    match qty {
        QuantityInput::Text(_) => "text",
        QuantityInput::Exact(_) => "decimal",
        QuantityInput::Base(_) => "quantity",
    }
}

fn main() {
    let _ = kind(QuantityInput::from("1"));
}
