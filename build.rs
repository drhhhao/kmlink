fn main() {
    println!("cargo:rerun-if-changed=ui/src-tauri/icons/icon.ico");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let mut res = tauri_winres::WindowsResource::new();
        res.set_icon_with_id("ui/src-tauri/icons/icon.ico", "32512");
        res.set_manifest(
            r#"<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity
        type="win32"
        name="Microsoft.Windows.Common-Controls"
        version="6.0.0.0"
        processorArchitecture="*"
        publicKeyToken="6595b64144ccf1df"
        language="*"
      />
    </dependentAssembly>
  </dependency>
</assembly>"#,
        );
        res.compile_for_everything().expect("编译 Windows 应用清单与图标资源失败");
    }
}
