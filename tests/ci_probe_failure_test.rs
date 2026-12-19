#[test]
fn deliberately_failing_probe() {
    panic!("throwaway probe: the ci result check must fail when a test fails");
}
