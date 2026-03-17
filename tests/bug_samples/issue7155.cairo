#[test]
fn test_enumerate_type_resolution() {
    // TODO(orizi): Remove the `_usize` suffix below once `NumericLiteral` automatically provides
    // a `Destruct` impl for types that implement it.
    for (k, v) in array![0, 1, 2_usize].into_iter().enumerate() {
        assert_eq!(k, v);
    }

    let mut iter = array![0, 1, 2].into_iter().enumerate();
    while let Option::Some((k, v)) = iter.next() {
        assert_eq!(k, v);
    }
}
