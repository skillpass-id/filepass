use std::io;

fn main() -> io::Result<()> {
    println!("cargo:rerun-if-changed=assets/filepass.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/filepass.ico");
        res.set("ProductName", "FilePass");
        res.set("FileDescription", "FilePass Encrypted P2P File Sync");
        res.set("CompanyName", "SuperSkiller.com ZRt.");
        res.set("LegalCopyright", "© 2026 SuperSkiller.com ZRt. (Kerek István)");
        res.compile()?;
    }
    Ok(())
}
