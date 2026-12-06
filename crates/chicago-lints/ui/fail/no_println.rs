// compile-flags: --crate-type lib
#![allow(dead_code)]

pub fn process(id: u32) {
    println!("processing {id}");
    eprintln!("error: {id}");
}

// `cfg(not(test))` is production code: must warn.
#[cfg(not(test))]
mod prod_only {
    pub fn noisy() {
        println!("production-only module");
    }
}

// `cfg(all(test, ..))` is test code: must NOT warn.
#[cfg(all(test, target_os = "linux"))]
mod linux_tests {
    pub fn ok() {
        println!("test-only");
    }
}

#[cfg(test)]
mod tests {
    pub fn ok_in_test() {
        println!("debug output in test — should NOT warn");
    }
}
