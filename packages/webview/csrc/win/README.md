# WebView2 SDK

The Windows build needs `WebView2.h` and `x64/WebView2LoaderStatic.lib` in this
folder. They are part of the NuGet package Microsoft.Web.WebView2 and are not in
the repository. To fetch them, run this in `packages/webview`:

    pwsh -NoProfile -File scripts\fetch-webview2-sdk.ps1 -Version <version> -Sha512 <hash>

The version and the hash (SHA-512 in base64) are on nuget.org. The package
README lists a version that works. The script writes the version it fetched to
`VERSION`.
