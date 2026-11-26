fn main() {
    println!("cargo:rerun-if-changed=playfair");
    let mut cc = cc::Build::new();
    cc.warnings(false);
    for file in ["playfair", "omg_hax", "hand_garble", "modified_md5", "sap_hash"] {
        cc.file(format!("playfair/{file}.c"));
    }
    cc.compile("mirror_playfair");
}
