#[cfg(test)]
mod conversion {

    use notify_rust::Urgency;

    #[test]
    fn urgency_from_int() {
        assert_eq!(Urgency::from(0), Urgency::Low);
        assert_eq!(Urgency::from(1), Urgency::Normal);
        assert_eq!(Urgency::from(2), Urgency::Critical);
        assert_eq!(Urgency::from(900), Urgency::Critical);
        assert_eq!(Urgency::from(u64::MAX), Urgency::Critical);
    }

    #[test]
    fn urgency_from_option_int() {
        assert_eq!(Urgency::from(Some(0)), Urgency::Low);
        assert_eq!(Urgency::from(Some(1)), Urgency::Normal);
        assert_eq!(Urgency::from(None), Urgency::Normal);
        assert_eq!(Urgency::from(Some(2)), Urgency::Critical);
    }

    #[test]
    fn str_into_urgency() {
        let u0: Urgency = "low".parse().unwrap();
        assert_eq!(u0, Urgency::Low);
    }

    #[test]
    fn urgency_from_str() {
        assert_eq!("low".parse().ok(), Some(Urgency::Low));
        assert_eq!("medium".parse().ok(), Some(Urgency::Normal));
        assert_eq!("Normal".parse().ok(), Some(Urgency::Normal));
        assert_eq!("NoRmaL".parse().ok(), Some(Urgency::Normal));
        assert_eq!("High".parse().ok(), Some(Urgency::Critical));
        assert_eq!("Hi".parse().ok(), Some(Urgency::Critical));
        assert_eq!("Critical".parse().ok(), Some(Urgency::Critical));
    }
}
