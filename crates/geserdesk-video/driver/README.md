# Virtual Display Driver 26.12.3 (x64)

`MttVDD.cat`, `MttVDD.dll` and `MttVDD.inf` are the unchanged files of
`VirtualDisplayDriver-x64.Driver.Only.zip` from
<https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/tag/26.12.3>
(SHA-256 of the zip: `9238068c6288e05445381e7bfb111d71e1a554d44f5f9293d5156d181c83c066`).
They are not part of GeserDesk: their licence is MIT, in `LICENSE.txt`, and they are signed by
SignPath Foundation. The signature covers their exact bytes, so do not edit them; to update,
replace all three from one release and the hashes in `src/driver.rs`.

`vdd_settings.xml` is GeserDesk's own: one monitor, the usual sizes at 60 Hz, no logs.
