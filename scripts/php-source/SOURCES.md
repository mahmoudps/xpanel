# PHP 5.4: sources, changes and open faults

`build.sh` builds PHP 5.4 on the server from the files below. Nothing is taken from a third party in binary form, and nothing is unpacked before its digest matches.

PHP 5.4 has had no release since 3 September 2015. The changes here close the published faults that apply to it, up to those published in December 2026. They do not make it a maintained version: the next fault is fixed only when somebody adds the fix here. Use it for old sites that no later version runs.

## Sources

| Part | File | SHA-256 | Where the digest comes from |
|---|---|---|---|
| PHP 5.4.45 | `php-5.4.45.tar.gz` of php.net | `25bc4723955f4e352935258002af14a14a9810b491a19400d76fcdfa9d04b28f` | php.net's own list of releases, and Debian's signed source metadata |
| PCRE 8.45 | `pcre-8.45.tar.bz2` of the project's SourceForge page | `4dae6fdcd2bb0bb6c37b5f97c33c2be954da743985369cddac3546e3218bffb8` | FreeBSD ports and Homebrew pin the same file |
| Zend OPcache 7.0.5 | `zendopcache-7.0.5.tgz` of PECL | `c8e4a23bcc78e6280f41b5020eac4825a810d77684d0ce10608bfa5bece9e9c0` | the content equals the project's tag `v7.0.5`; the MD5 equals Fedora's |
| Time zones 2026f | `timezonedb-2026.6.tgz` of PECL | `17241d407602c04083b27d469b9c3362558bdac5e62b5940ac3dfdc430686d00` | FreeBSD ports pin the same file |

Everything else comes from the system and gets its updates: OpenSSL, libcurl, libxml2, ICU, FreeType, libjpeg, libpng, oniguruma, libmcrypt (on Enterprise Linux 8 and 9 from EPEL, on 10 from Remi's repository), SQLite and zlib. PCRE is the exception. PHP 5.4 needs its first generation, which has no updates any more and which newer systems do not carry, so 8.45, its last release, is linked in.

PHP, OPcache and the time zones are under the PHP License 3.01, PCRE under the BSD licence. The package holds both texts.

## The changes

| File | What it is |
|---|---|
| `security.patch` | The fixes listed below. |
| `parsers.patch` | The parsers that re2c 4.4 writes from the changed `.re` files (`re2c -W -i --no-generation-date -b`), and nothing written by hand. |
| `openssl.patch` | The change to OpenSSL 1.1 and 3. |
| `libraries.patch` | What the current libraries need, listed below. |
| `opcache.patch` | Fixes for OPcache 7.0.5. |

They apply without any tolerance: a hunk that does not fit exactly stops the build.

### Security fixes

`php-src` is PHP's own repository. `backport` is `github.com/remicollet/php-src-security`, where the same fixes are maintained for 5.6 and later; a commit there names the one it copies.

Taken are the published security fixes for the code that 5.4 has, and of the later crash fixes those that data from outside can reach: a visitor's input, an uploaded file, the answer of another server.

The third column compares each change with its origin by machine, line by line, without tests, notes and generated files:

- `as is`: the same lines (212 of 270).
- `subset`: only lines of the origin; the others are for code that 5.4 does not have (14).
- `n of m lines differ`: 5.4's code around it is older; these lines were written for it (29).
- `rewritten`: several fixes of one function in one change (15).

| Commit | Origin | Compared | Title |
|---|---|---|---|
| `be19dbcb84` | php-src | as is | Fixed bug #70755: fpm_log.c memory leak and buffer overflow |
| `6297a117d7` | php-src | as is | Fixed bug #71323 - Output of stream_get_meta_data can be falsified by its input |
| `54c210d2ea` | php-src | as is | Fix bug #71459 - Integer overflow in iptcembed() |
| `f4d7bbf4ac` | php-src | as is | backport the escapeshell* functions hardening branch |
| `686a17893a` | php-src | as is | add missing headers for SIZE_MAX |
| `377d353c9f` | php-src | as is | add error check to sysconf call |
| `95433e8e33` | php-src | as is | Fix bug #71798 - Integer Overflow in php_raw_url_encode |
| `f8dd10508b` | php-src | as is | Fixed bug #71906: AddressSanitizer: negative-size-param (-1) in mbfl_strcut |
| `fe13566c93` | php-src | as is | Fixed bug #71527 Buffer over-write in finfo_open with malformed magic file |
| `4b0b1cec00` | php-src | as is | fix borked mainstream patch |
| `b15f0ecc0f` | php-src | as is | Fix for bug #71912 (libgd: signedness vulnerability) |
| `fd9689745c` | php-src | as is | Fix bug #72061 - Out-of-bounds reads in zif_grapheme_stripos with negative offset |
| `d650063a04` | php-src | as is | Fix bug #72093: bcpowmod accepts negative scale and corrupts _one_ definition |
| `082aecfc3a` | php-src | as is | Fix bug #72094 - Out of bounds heap read access in exif header processing |
| `dccda88f27` | php-src | as is | Fix bug #72099: xml_parse_into_struct segmentation fault |
| `61c7a06e7c` | php-src | as is | Fix memory leak |
| `abd159cce4` | php-src | as is | Fix bug #72114 - int/size_t confusion in fread |
| `41fc3c76e9` | php-src | as is | Add check for string overflow to all string add operations |
| `0da8b8b801` | php-src | as is | Fix bug #72135 - don't create strings with lengths outside int range |
| `97eff7eb57` | php-src | as is | Fix bug #72241: get_icu_value_internal out-of-bounds read |
| `e955913115` | php-src | as is | Better fix for bug #72135 |
| `f96ebb0986` | php-src | as is | Fix #66387: Stack overflow with imagefilltoborder |
| `489fd56fe3` | php-src | as is | Fix bug #72275: don't allow smart_str to overflow int |
| `88746d60ab` | php-src | as is | Fix bug #72400 and #72403 - prevent signed int overflows for string lengths |
| `7722455726` | php-src | as is | Fixed #72339 Integer Overflow in _gd2GetHeader() resulting in heap overflow |
| `e9ac8954be` | php-src | as is | Fix bug #72298	pass2_no_dither out-of-bounds access |
| `5b597a2e5b` | php-src | as is | Fix bug #72402: _php_mb_regex_ereg_replace_exec - double free |
| `3f627e580a` | php-src | as is | Fixed ##72433: Use After Free Vulnerability in PHP's GC algorithm and unserialize |
| `f6aef68089` | php-src | as is | Fix bug #72434: ZipArchive class Use After Free Vulnerability in PHP's GC algorithm and unserialize |
| `6c5211a0ce` | php-src | as is | Fix bug #72455:  Heap Overflow due to integer overflows |
| `7f428cae88` | php-src | as is | fix build |
| `c395c6e5d7` | php-src | as is | iFixed bug #72446 - Integer Overflow in gdImagePaletteToTrueColor() resulting in heap overflow |
| `25bd11cf27` | php-src | as is | Fix the fix for #72403 on nl2br |
| `7b2c22696a` | php-src | as is | Fixed bug #72512 gdImageTrueColorToPaletteBody allows arbitrary write/read access |
| `e1ba58f068` | php-src | as is | Fix bug #70480 (php_url_parse_ex() buffer overflow read) |
| `98b9dfaec9` | php-src | as is | Fix for HTTP_PROXY issue. |
| `aca4f65c7e` | php-src | as is | CS fix and comments with bug ID |
| `0218acb7e7` | php-src | as is | Fix for bug #72513 |
| `81406c0c1d` | php-src | as is | Fix fir bug #72520 |
| `aa82e99ed8` | php-src | as is | Fix bug #72533 (locale_accept_from_http out-of-bounds access) |
| `3798eb6fd5` | php-src | as is | Fix bug #72562 - destroy var_hash properly |
| `eebcbd5de3` | php-src | as is | Fix bug #72603: Out of bound read in exif_process_IFD_in_MAKERNOTE |
| `41131cd41d` | php-src | as is | Fix bug #72618: NULL Pointer Dereference in exif_process_user_comment |
| `928aecc002` | php-src | subset | fix #72512, invalid read or write for palette image when invalid transparent index is used |
| `8dc5ffa479` | php-src | as is | fix #72519, possible OOB using imagegif |
| `8ebdb1f5fd` | php-src | as is | Improve fix for #72520 |
| `f5622f5c87` | php-src | as is | Fix #72709: imagesetstyle() causes OOB read for empty $styles |
| `4f861b6071` | php-src | as is | Fix bug #72716 - initialize buffer before read |
| `ae3b2078ea` | php-src | as is | Fix #72823: strtr out-of-bound access |
| `1bb92d5212` | php-src | as is | #72085: SEGV on unknown address zif_xml_parse |
| `448c9be157` | php-src | as is | Fix bug #72663 - destroy broken object when unserializing |
| `8763c6090d` | php-src | as is | Fix bug #72681 - consume data even if we're not storing them |
| `95d09e4b5e` | php-src | as is | Fix bug #70436: Use After Free Vulnerability in unserialize() |
| `639f7fde6a` | php-src | as is | Improve fix for #72663 |
| `e018ff094f` | php-src | as is | Fix bug #72771: ftps:// opendir wrapper is vulnerable to protocol downgrade attack |
| `6dbb1ee46b` | php-src | as is | Fixed bug #72627: Memory Leakage In exif_process_IFD_in_TIFF |
| `a3598dd7c9` | php-src | as is | Fix bug#72697 - select_colors write out-of-bounds |
| `1bd103df00` | php-src | as is | Fix bug #72730 - imagegammacorrect allows arbitrary write access |
| `1cd6bc6463` | php-src | subset | Fix for bug #72807 - do not produce strings with negative length |
| `d6a43a8562` | php-src | as is | Fix bug #72836 - integer overflow in base64_decode caused heap corruption |
| `24d741d376` | php-src | as is | Fix bug #72848 - integer overflow in quoted_printable_encode caused heap corruption |
| `b9e81e5844` | php-src | as is | Fixed bug #72849 - integer overflow in urlencode |
| `35a8ed2f62` | php-src | as is | Fix bug #72850 - integer overflow in uuencode |
| `40bd921cea` | php-src | as is | Fix TSRM build |
| `9164dc11e2` | php-src | as is | Fix #72714: _xml_startElementHandler() segmentation fault |
| `52793c14d9` | php-src | as is | Improvements to fix #72714, suggested by nikic |
| `b740bb3987` | php-src | as is | Fixed bug #72907 (null pointer deref, segfault in gc_remove_zval_from_buffer (zend_gc.c:260)) |
| `dad793630d` | php-src | as is | Fix #73025: Heap Buffer Overflow in virtual_popen of zend_virtual_cwd.c |
| `d787b0ea13` | php-src | as is | ensure null termination |
| `669fda00b7` | php-src | subset | Bug #73058 crypt broken when salt is 'too' long |
| `b578580e88` | php-src | as is | Same issue as #72926 in another place. |
| `b7259b71b4` | php-src | as is | Fix #72994: mbc_to_code() out of bounds read |
| `19866fb76c` | php-src | 2 of 92 lines differ | Fix various int size overflows. |
| `ba5ac0d360` | php-src | subset | Add more checks for int overflow |
| `6d55ba2656` | php-src | as is | Fix bug #73007: add locale length check |
| `65c8caafa8` | php-src | as is | Also fix overflow in wordwrap |
| `ecb7f58a06` | php-src | as is | Fix bug #73029 - Missing type check when unserializing SplArray |
| `7381d4c00e` | php-src | as is | Add check in fgetcsv in case sizeof(unit) != sizeof(size_t) |
| `6a7cc8ff85` | php-src | as is | Fix bug #73052 - Memory Corruption in During Deserialized-object Destruction |
| `28f80baf3c` | php-src | 1 of 8 lines differ | Fix bug #72293 - Heap overflow in mysqlnd related to BIT fields |
| `363c2524dd` | php-src | as is | fix C89 conformity |
| `8fd0e0285f` | php-src | as is | missed semicolon |
| `6682673070` | php-src | as is | Fix #73100: session_destroy null dereference in ps_files_path_create |
| `33a8af0510` | php-src | 1 of 8 lines differ | Fix bug #73073 - CachingIterator null dereference when convert to string |
| `a22175b06f` | php-src | 18 of 31 lines differ | Formatting. Fix possible memory corruption in FPM SHM management |
| `e1709b7e58` | php-src | as is | Fix bug #73082 |
| `0e6fe3a4c9` | php-src | subset | Fix bug #73147: Use After Free in PHP7 unserialize() |
| `1c0e9126fb` | php-src | as is | Fix bug #73150: missing NULL check in dom_document_save_html |
| `99bf19c177` | php-src | 1 of 6 lines differ | Check next_index_insert failure in ADD_ARRAY_ELEMENT |
| `29e2a204fb` | php-src | as is | Fixed bug #73174 - heap overflow in php_pcre_replace_impl |
| `da7e89cde8` | php-src | as is | Fix bug #73189 - Memcpy negative size parameter php_resolve_path |
| `9acfb1a3a5` | php-src | as is | Fix #73213: Integer overflow in imageline() with antialiasing |
| `40e7baab3c` | php-src | 2 of 34 lines differ | Fix bug #73190: memcpy negative parameter _bc_new_num_ex |
| `631173aa5c` | php-src | as is | Really fix bug #73017 |
| `8ea01d5f19` | php-src | as is | Apparently negative wordwrap is a thing and should work as length = 0. |
| `d3eb58332a` | php-src | as is | Add more locale length checks, due to ICU bugs. |
| `d946d10293` | php-src | as is | Bug #73218: add mitigation for ICU int overflow |
| `b061fa909d` | php-src | as is | Fix bug #73192 |
| `8259130b6b` | php-src | as is | Fix for #73240 - Write out of bounds at number_format |
| `8822f7c9f0` | php-src | as is | fix bug #73275 - crash in openssl_encrypt function |
| `96a8cf8e1b` | php-src | as is | Fix bug #73293 - NULL pointer dereference in SimpleXMLElement::asXML() |
| `85a22a0af0` | php-src | as is | Fix bug #73276 - crash in openssl_random_pseudo_bytes function |
| `c1112ff323` | php-src | as is | fix tsrm |
| `43ccf23d70` | php-src | as is | Clear FG(user_stream_current_filename) when bailing out |
| `cc08cbc84d` | php-src | as is | Fix #73280: Stack Buffer Overflow in GD dynamicGetbuf |
| `b25009fc2c` | php-src | as is | #72482, Ilegal write/read access caused by gdImageAALine overflow |
| `6499581af7` | php-src | subset | Fix #72482: Ilegal write/read access caused by gdImageAALine overflow |
| `863d37ea66` | php-src | as is | Fix #72696: imagefilltoborder stackoverflow on truecolor images |
| `1fd18821e0` | php-src | subset | More string length checks & fixes |
| `b044a7429e` | php-src | as is | add missing RETURN_STRINGL_CHECK |
| `5049ef2f1c` | php-src | as is | Fix #73549: Use after free when stream is passed to imagepng |
| `9befad6fc2` | php-src | as is | Cleanup parse_url() gotos |
| `f0f68c7274` | php-src | as is | Cleanup parse_url() query/fragment handling |
| `2d19c92fc2` | php-src | subset | Make php_url_parse_ex() respect length argument |
| `bc85678df3` | php-src | as is | Add more mbfl string size checks (bug #73505) |
| `16b3003ffc` | php-src | as is | Fix bug #73825 - Heap out of bounds read on unserialize in finish_nested_data() |
| `1cda0d7c2f` | php-src | as is | Fix bug #73737 FPE when parsing a tag format |
| `900b17b15f` | php-src | as is | Fix printf modifier |
| `7e49e8e797` | php-src | as is | Fix open_basedir check for glob:// opendir wrapper |
| `0ab1af7d3e` | php-src | subset | Update more functions with path check |
| `50b38322b9` | php-src | as is | Fix typo |
| `f1b2afc9d9` | php-src | as is | Fix #73868: DOS vulnerability in gdImageCreateFromGd2Ctx() |
| `d2274b01cb` | php-src | as is | Fix #73869: Signed Integer Overflow gd_io.c |
| `89637c6b41` | php-src | as is | Fix bug #74651 - check EVP_SealInit as it can return -1 |
| `8dc4f4dc9e` | php-src | as is | Fix #74435: Buffer over-read into uninitialized memory |
| `37acebcc8c` | php-src | as is | Fixed bug #72535 arcfour encryption stream filter crashes php |
| `8d6e958867` | php-src | as is | Fixed bug #75571: Potential infinite loop in gdImageCreateFromGifCtx |
| `36239fee36` | php-src | as is | Fix bug #75981: prevent reading beyond buffer start |
| `d20bebfe13` | php-src | as is | Do not set PR_SET_DUMPABLE by default |
| `b4e4788c44` | php-src | 2 of 3 lines differ | Fix #76130: Heap Buffer Overflow (READ: 1786) in exif_iif_add_value |
| `06d309fd7a` | php-src | as is | Fix bug #76249 - fail on invalid sequences |
| `ee76a5ae5a` | php-src | as is | Fix tsrm_ls |
| `1baeae4270` | php-src | as is | Fix bug #76423 - Int Overflow lead to Heap OverFlow in exif_thumbnail_extract of exif.c |
| `3462efa386` | php-src | as is | Fix bug #76557: heap-buffer-overflow (READ of size 48) while reading exif data |
| `78bffa72c1` | php-src | as is | Fix null pointer deref in qprint-encode filter (bug #77231) |
| `7a12dad4dd` | php-src | as is | Fix #77270: imagecolormatch Out Of Bounds Write on Heap |
| `6d9dcae7b2` | backport | as is | Fix #77431 SplFileInfo::__construct() accepts NUL bytes |
| `3f875bf0da` | backport | as is | Fix integer overflows on 32-bits |
| `67d1a5b7d7` | backport | as is | Fix bug #77540 - Invalid Read on exif_process_SOFn |
| `ac4a9cd56f` | backport | as is | Fix bug #77563 - Uninitialized read in exif_process_IFD_in_MAKERNOTE |
| `0c78ce21f9` | backport | as is | Fix bug #77630 - safer rename() procedure |
| `467239f10a` | backport | subset | SQLite3: add DEFENSIVE config for SQLite >= 3.26.0 as a mitigation strategy against potential security flaws |
| `1e7511f247` | backport | as is | Fix bug #77753 - Heap-buffer-overflow in php_ifd_get32s |
| `1f2fdcd9a2` | backport | as is | Fixed bug #77831 - Heap-buffer-overflow in exif_iif_add_value in EXIF |
| `8b4b035dcd` | backport | as is | Pointer arithmetic on void pointers is illegal |
| `7cbf6a0ca9` | backport | as is | Fix bug #77950 - Heap-buffer-overflow in _estrndup via exif_process_IFD_TAG |
| `fde7833378` | backport | as is | Fix #77973: Uninitialized read in gdImageCreateFromXbm |
| `aabd02d6dd` | backport | as is | Fix bug #78069 - Out-of-bounds read in iconv.c:_php_iconv_mime_decode() due to integer overflow |
| `9e0574adfd` | backport | as is | Fix bug #77988 - heap-buffer-overflow on php_jpg_get16 |
| `7de8c0284c` | backport | as is | Fix bug #77967 - Bypassing open_basedir restrictions via file uris |
| `13cbda6401` | backport | as is | Fix bug #78222 (heap-buffer-overflow on exif_scan_thumbnail) |
| `63c0ed60c2` | backport | as is | Fix bug #78256 (heap-buffer-overflow on exif_process_user_comment) |
| `c69bcb212b` | backport | as is | Fix bug #78599 (env_path_info underflow can lead to RCE) (CVE-2019-11043) |
| `e6614bec92` | backport | as is | Fix #78878: Buffer underflow in bc_shift_addsub |
| `4fe7ea95d9` | backport | as is | Fix #78863: DirectoryIterator class silently truncates after a null byte |
| `7dffbc16e4` | backport | as is | Fix bug #78793 |
| `b02ca1de8e` | backport | as is | Fixed bug #78910 |
| `9db5a8f58d` | backport | as is | Fix #79099: OOB read in php_strip_tags_ex |
| `31b5f37365` | backport | as is | Fix bug #79037 (global buffer-overflow in `mbfl_filt_conv_big5_wchar`) |
| `c24976f086` | backport | as is | Fix MSVC build |
| `0ec0b03013` | backport | subset | More checks for php_strip_tags_ex |
| `a8b5510a30` | backport | as is | Fix bug #79221 - Null Pointer Dereference in PHP Session Upload Progress |
| `5ac3ebcd4f` | backport | as is | Fixed bug #79282 |
| `c3582855b8` | backport | as is | Fix bug #79329 - get_headers should not accept \0 |
| `258ad37fe3` | backport | as is | Fix bug #79330 - make all execution modes consistent in rejecting \0 |
| `26770fed55` | backport | as is | Fix bug #79465 - use unsigneds as indexes. |
| `6117c16263` | backport | as is | ZTS |
| `a41cbed453` | backport | 4 of 12 lines differ | Backports from 7.2.31 |
| `5389b1e6bb` | backport | as is | Fix #79877: getimagesize function silently truncates after a null byte |
| `bcec8f78b5` | backport | as is | ZTS fix |
| `21babd0059` | backport | as is | Do not decode cookie names anymore |
| `5aff65ea80` | backport | as is | Fix #77423: parse_url() will deliver a wrong host to user |
| `7d335cd0e3` | backport | as is | Alternative fix for bug 77423 |
| `8c5f6de5fd` | backport | as is | Fix bug #80672 - Null Dereference in SoapClient |
| `4f0e59ad85` | backport | as is | Fix build |
| `5261ef7695` | backport | as is | Fix #81122: SSRF bypass in FILTER_VALIDATE_URL |
| `dc8bf8fff0` | backport | as is | Fix warning |
| `0f2a7ebf53` | backport | as is | Fix bug #81026 (PHP-FPM oob R/W in root process leading to priv escalation) |
| `9bad6bc2e3` | backport | as is | Fix #81420: ZipArchive::extractTo extracts outside of destination |
| `1716e3d799` | backport | as is | Fix #79971: special character is breaking the path in xml function |
| `b61062df2c` | backport | as is | fix ZTS |
| `569b03f039` | backport | as is | Fix bug #81719: mysqlnd/pdo password buffer overflow |
| `96994a42d2` | backport | as is | Fix #81727: Don't mangle HTTP variable names that clash with ones that have a specific semantic meaning. |
| `54dc032cc9` | backport | as is | Fix #81740: PDO::quote() may return unquoted string |
| `2d4b216a2f` | backport | as is | crypt: Fix validation of malformed BCrypt hashes |
| `e759a17d91` | backport | as is | crypt: Fix possible buffer overread in php_crypt() |
| `26446b7cef` | backport | as is | Fix array overrun when appending slash to paths |
| `810a921fd5` | backport | as is | Fix repeated warning for file uploads limit exceeding |
| `d7a2ae1ded` | backport | as is | Introduce max_multipart_body_parts INI |
| `889d5e054f` | backport | as is | Fix VC11 compatibility |
| `06b30216e8` | backport | as is | Increase random bytes in HTTP Digest authentication for SOAP Minimal fix for GHSA-76gg-c692-v2mw |
| `f477a112a9` | backport | as is | Sanitize libxml2 globals before parsing |
| `a911a06e92` | backport | as is | fix backport |
| `5a59bf1e4c` | backport | as is | Fix GHSA-wpj3-hf5j-x4v4: __Host-/__Secure- cookie bypass due to partial CVE-2022-31629 fix |
| `acadcd6a81` | backport | as is | Fix GHSA-w8qr-v226-r27w |
| `99b060baf5` | backport | as is | Fix GHSA-3qgc-jrrr-25jv |
| `899fc5efdd` | backport | as is | Fix GHSA-3qgc-jrrr-25jv - VC11 |
| `7d5c7c597f` | backport | as is | Fix GHSA-9pqp-7h25-4f32 |
| `6119b5b20b` | backport | as is | Fix GHSA-p99j-rfp4-xqvq |
| `c29633dbbc` | backport | as is | Fix GHSA-94p6-54jq-9mwp |
| `2037761bc8` | backport | as is | Fix GHSA-c5f2-jwm7-mmq2: stream HTTP fulluri CRLF injection |
| `013befd9cf` | backport | as is | Fix GHSA-r977-prxv-hc43 |
| `55f2455e78` | backport | as is | Fix #74267: segfault with streams and invalid data |
| `7c59254cb4` | backport | as is | GHSA-m33r-qmcv-p97q: [soap] Fix use-after-free after header parsing failure with SOAP_PERSISTENCE_SESSION |
| `2000ef9d03` | backport | as is | GHSA-hmxp-6pc4-f3vv: [soap] Fix broken Apache map value NULL check |
| `3322601b31` | backport | as is | GHSA-7qg2-v9fj-4mwv: [fpm] XSS within status endpoint |
| `7df1c2b14e` | backport | as is | ext/openssl: openssl_encrypt() zend mm heap overflow on AES-WRAP-PAD mode. |
| `237b2b14ca` | backport | 30 of 30 lines differ | GHSA-85c2-q967-79q5: [soap] Fix stale SOAP_GLOBAL(ref_map) pointer with Apache Map |
| `579a172ceb` | backport | 62 of 137 lines differ | Avoid state corruption via bailout |
| `596a1f2b38` | backport | 62 of 133 lines differ | Fix GHSA-h35g-vwh6-m678: Mysqlnd - various heap buffer over-reads |
| `2265cc6308` | backport | 49 of 348 lines differ | Harden mysqlnd malformed packet handling |
| `95cf7e910a` | backport | as is | Fix GHSA-588p-2r25-9crr: Heap over-reads in mysqlnd packet parsers |
| `243c5bb056` | backport | rewritten | Fix #78719: http wrapper silently ignores long Location headers |
| `21f054c709` | backport | rewritten | Fixes #79265: Improper injection of Host header when using fopen for http requests |
| `c35b9ecf40` | backport | rewritten | Reduce code duplication in HTTP header checks |
| `71315aa951` | backport | rewritten | Don't treat any WS as start of header |
| `005749edf0` | backport | rewritten | Fix GHSA-ghsa-v8xr-gpvj-cx9g: http header folding |
| `08f458db08` | backport | rewritten | Fix GHSA-pcmh-g36c-qc44: http headers without colon |
| `cd902f9453` | backport | rewritten | Fix GHSA-52jp-hrpf-2jff: http redirect location truncation |
| `83725d9b3d` | backport | rewritten | [http] Fix out-of-bounds read on empty Location header |
| `dac556e041` | backport | rewritten | ext/standard: Fix 1-char relative Location redirects after GH-23467 |
| `7e6f45658a` | backport | rewritten | Fix GHSA-hgf5-96fm-v528: http user header check of crlf |
| `69970899ac` | backport | rewritten | Fix GHSA-fpwc-w8rq-cr92: strip credentials from user headers on cross-origin redirects |
| `5891381028` | backport | rewritten | Fix GHSA-f6gg-rchx-xw8j: mixed case HTTPS and FTPS |
| `5826df3705` | backport | rewritten | Fix GHSA-mmf9-xm3v-hg2x: quadratic folded header concatenation |
| `cd4b3e44ae` | backport | 6 of 32 lines differ | Fix GHSA-3cr5-j632-f35r: Null byte in hostnames |
| `93177e5d52` | backport | as is | Fix GHSA-453j-q27h-5p8x |
| `b942cc45e1` | backport | 16 of 16 lines differ | Fix GHSA-www2-q4fc-65wf |
| `e744467c93` | backport | 2 of 2 lines differ | Fix #71848: getimagesize with $imageinfo returns false |
| `30905c84d5` | backport | as is | Fix GHSA-rgrp-mwpx-f6rm: unbounded recursion in ext/soap XML parsing and decoding |
| `746e209d59` | backport | 8 of 18 lines differ | Fix GHSA-cj93-vc83-wgqv |
| `c16c83c5f9` | backport | as is | Fix heap-buffer-overflow in convert stream filters with NUL in line-break-chars |
| `d606f1c7d9` | backport | as is | Fix GHSA-ch8v-r6jh-4vvr: encode 0xFF in FILTER_SANITIZE_ENCODED |
| `15be08427d` | backport | as is | Fix GHSA-q23r-hr55-xmpg: out-of-bounds read on empty SOAP-ENC:arraySize |
| `1a502ecc4b` | backport | 4 of 8 lines differ | Fix GHSA-5j3f-64r7-f564: PATH_INFO underflow in CGI init_request_info() |
| `a539653a74` | backport | subset | Fix GHSA-qc49-hpvq-g2w6: Drain unread request bodies |
| `427d381851` | backport | 29 of 67 lines differ | Fix GHSA-3mg3-cr28-46gc: FPM XSS within status endpoint via user and script |
| `aa481ab4b2` | backport | as is | Fix GHSA-4646-p932-gw34: keep SOAP DTD alive during cleanup |
| `9a98666be1` | backport | 4 of 10 lines differ | Fix GHSA-gr4f-wgx5-jpfv: DATEG(tzcache) use-after-free |
| `d9b649452a` | backport | 2 of 6 lines differ | Fix GHSA-fm2m-fjf5-v3cp: RCE via corrupted session file |
| `169ee58ebb` | backport | 1 of 2 lines differ | Fix GHSA-8mvj-9vcm-2r68: validate the session ID before building a files handler path |
| `41ebd827c1` | backport | as is | Fix GHSA-658j-r8rw-q6mx: session.upload_progress.enabled is off by default |
| `5891381028` | backport | subset | Fix GHSA-f6gg-rchx-xw8j: mixed case HTTPS and FTPS |
| `e169d612bc` | backport | as is | Fix GHSA-jm4m-qfqx-967m: FPM worker stdio pipe fd closed twice |
| `5f9dd3f28c` | backport | as is | Set SG(rfc1867_uploaded_files) to null after destroy |
| `80d03f2d95` | backport | 32 of 98 lines differ | Fix GHSA-626f-5vcj-8h2p: request temp files left on disk when the request ends abnormally |
| `9763aa013f` | backport | 24 of 162 lines differ | Fix GHSA-8w5p-3fr7-83xp, GHSA-m3cg-vcm6-v2vc: multibyte shell escaping |
| `b274b84a76` | backport | as is | Fix GHSA-q8fm-p8fx-h6r6: FPM XSS in status.html via innerHTML |
| `6945d64f70` | backport | rewritten | soap: reject self-referential schema group and attributeGroup fix-up |
| `610b335f1f` | backport | rewritten | Fix GHSA-2j6r-mvv5-p6pf: unbounded recursion in ext/soap schema group and attributeGroup fix-up |
| `7d0baa8ae0` | php-src | as is | ext/soap: fix DTD node being matched as an element |
| `13cf6b4254` | backport | as is | libgd patch for CVE-2026-9672 |
| `de31324c22` | php-src | as is | Fix bug #64938: libxml_disable_entity_loader setting is shared between threads |
| `4308c868f9` | php-src | as is | Fixed bug #70979 crash with bad soap request |
| `469820048d` | php-src | as is | Fix libmagic buffer overflow issue (CVE-2019-18218) |
| `e8b7698f5e` | php-src | as is | Fixed parsing of strange formats with mixed month/day and time strings |
| `434e74fa3d` | php-src | 4 of 4 lines differ | Fix GHSA-4w77-75f9-2c8w |
| `7774891f16` | php-src | 4 of 20 lines differ | Fix out-of-bounds reads parsing ftp:// wrapper server replies |
| `35fde02e42` | php-src | as is | ext/ftp: fix out-of-bounds read in ftp_get() ASCII CRLF translation |
| `1c4bf04783` | php-src | as is | ext/soap: fix NULL deref on malformed HTTP status line |
| `0549c8e054` | php-src | 1 of 1 lines differ | ext/filter: fix use-after-free in parse_str() with filter.default |
| `2cea4a358d` | php-src | as is | ext/gd: fix undefined behavior with GIFs with problematic LZW compression data |
| `9f23a4de63` | php-src | 1 of 2 lines differ | Bound getSingletonPos before reading the next separator (#23350) |
| `f868473e5b` | php-src | subset | ext/intl: Fix NULL deref in locale_parse() and locale_get_all_variants() |
| `0fa13028cb` | php-src | 1 of 17 lines differ | Fix out-of-bounds read in exif tag reading |
| `418da85f15` | php-src | as is | Fix #71606: Segmentation fault mb_strcut with HTML-ENTITIES |
| `209f4c296e` | php-src | 6 of 6 lines differ | Fix #66049 Typemap can break parsing in parse_packet_soap leading to a segfault |
| `4fe696ea35` | backport | as is | Fix bug #78793 for 5.6: maker note entries past a guessed offset |
| `044c2f7a2c` | backport | as is | Fix bug #78876 for 5.6: bound the length of a POST variable |
| `b4212dd486` | backport | as is | Fix GHSA-m8rr-4c36-8gq4: cast the -d value check to unsigned char |

### OPcache

| Commit | Origin | Compared | Title |
|---|---|---|---|
| `8026001943` | php-src | as is | Fixed bug #69549 (Memory leak with opcache.optimization_level=0xFFFFFFFF) |
| `79cd9a18b5` | php-src | as is | Fixed bug #70237 (Empty while and do-while segmentation fault with opcode on CLI enabled). |
| `8e2f658f49` | php-src | as is | Fixed bug #71843 (null ptr deref ZEND_RETURN_SPEC_CONST_HANDLER) |
| `35f6f9b0db` | php-src | as is | Fix use-after-free of ZCG(cwd) in Zend Optimizer |
| `0045d16863` | php-src | as is | Fixes #72590: Opcache restart with kill_all_lockers does not work |
| `ef75ddd4f9` | php-src | as is | Fixed bug #73402 (Opcache segfault when using class constant to call a method) |
| `ead6f025c2` | php-src | changed for 7.0.5 | Fix GH-24319: Make OPcache hash entry publication and indirection atomic (GHSA-846w-7xwm-8x7c) |

### Changes for current libraries

| Library | Change |
|---|---|
| ICU | Three headers are named that ICU's own headers no longer bring in. |
| libxml2 | A macro that libxml2 2.15 no longer has is left out, as in `85705eda71`. |
| oniguruma | The fields of a compiled pattern are read through functions. Text that is not valid in the encoding of the `mb_ereg` functions is matched byte by byte (`php_mbregex_encoding()`, written for this build): 5.4 takes EUC-JP where a page names no encoding, and a current oniguruma refuses an Arabic or UTF-8 pattern then. |
| zlib | The entries of its checksum table have 32 bits. |
| timezonedb | The 64-bit copy of the data is skipped, as PHP 5.6 does since `957aa220aa` and `f94bcb1026`; before, the place and the comment of a time zone were wrong. |

### OpenSSL

PHP 5.4 was written for OpenSSL 0.9 and 1.0, which no supported system has. `openssl.patch` is what the PHP 5.6 packages of `packages.sury.org` are built with today, merged into 5.4:

| Origin | What it changes |
|---|---|
| `Use-OpenSSL-1.1-compatibility-patch-when-built-with-` (Debian PHP maintainers, 2017), the form of PHP 7.1's own `ext/openssl/openssl.c` | Structures are read and written through the functions of OpenSSL 1.1. The layer for older versions is left out. |
| `Add minimal OpenSSL 3.0 patch` (2022) | A constant that OpenSSL 3 no longer has. |
| `26a51e8d7a`, `7d2a2c7dc0`, `e0bafc6da4` of php-src | `openssl_csr_get_public_key()` returns the public part only, and frees what it read. |
| `62b489287e` of php-src, one check | `openssl_pkey_export_to_file()` on a file that cannot be written. |
| `Fix bug #79589` of php-src | A server that closes without a farewell is read to its end, as before OpenSSL 3. |
| `34eb6b53cc`, `9b094be5f7`, `ff1c97f0aa` of php-src and `php_openssl_cipher_init()` of PHP 7.1 | Each step of `openssl_digest()`, `openssl_encrypt()`, `openssl_decrypt()`, `openssl_sign()` and `openssl_verify()` is checked. With OpenSSL 3 an old cipher or digest ended the process, and it still does in PHP 5.6; here the function returns `false`. |
| `ext/openssl/xp_ssl.c` of PHP 5.6 and 7.2 | `tls://` speaks every version from TLS 1.0 that the system allows, where 5.4 spoke TLS 1.0 only. SSLv2 and SSLv3 are refused with a warning. |

What a system's OpenSSL no longer offers, PHP 5.4 cannot offer there: SSLv2 and SSLv3 everywhere; with OpenSSL 3 also the ciphers of its legacy provider (DES, RC2, RC4, Blowfish, CAST5, IDEA, SEED) and the digests MD4 and Whirlpool, on Ubuntu 22.04 RIPEMD-160 too. `openssl_seal()` takes RC4 when it is told no cipher, and returns `false` then. Enterprise Linux 9 and later refuse signatures with SHA-1. PHP's own `md5()`, `sha1()`, `hash()` and `mcrypt_*()` are not affected.

The extension was built and tested with OpenSSL 1.1.1k (Enterprise Linux 8), 3.0.2 (Ubuntu 22.04), 3.0.13 (Ubuntu 24.04), 3.0.22 (Debian 12), 3.5.5 (Ubuntu 26.04) and 3.5.10 (Debian 13, Enterprise Linux 9 and 10).

## Fixes that were left out

| Commit | Why |
|---|---|
| `0525574913` | the number is an int, on 64-bit systems the buffer already holds it |
| `bab0b99f37` | undone upstream (bug 74216) |
| `f7c43b8c72` | not a security fix |
| `a743496485` | the tests of 95cf7e910a only |
| `f901bec494` | the libxml streams of 5.4 never read the Content-Type header (CVE-2025-1219) |
| `b6004a043c` | the libxml streams of 5.4 never read the Content-Type header (CVE-2025-1219) |
| `f67ccd4a7b` | 5.4 has no JEWISH_MONTH_NAME(year) whose index went out of bounds |
| `295303b590` | undone upstream by 669fda00b7, which holds the final fix |
| `1a840b9af0` | the freed text is not used again in 5.4: its status check returns first |
| `40b8105cca` | a leak only, in code that the site's own author writes |
| `3c5742ebd7` | a leak only, freed at the end of the request |
| `c8778eb293` | types only, 5.4 has them so already |
| `0f8cf3b849` | the piecewise reader of a posted form came with 5.6; 5.4 reads it whole |
| `03f280c058` | for the Windows compiler only |
| `023c8cbfe5` | gd_interpolation.c is not in 5.4 |
| `2a58d1391f` | 5.4 turns the value into text before this line |
| `99eec43bb4` | a text is never longer than an int in PHP 5 (the 5.6 branch took the test only) |
| `2a922a30b3` | mysqlnd of 5.4 does not know the character set gb18030 |
| `3f65a60b65` | the bounded tag name is already in 5.4 |
| `58d2f1d881` | glibc's character tables cover signed char, and every supported system uses glibc |
| `165bb67d89` | 5.4 only compares CN_match with the common name and knows no subjectAltName; the fallback this fixes does not exist |
| `584aa03945` | php_openssl_matches_wildcard_name does not exist in 5.4 |
| `f6b687fa06` | 5.4 compares IPv4 clients only, whole addresses |
| `c147d90dbf` | the optimizer step it corrects is not in 7.0.5 |
| `940c68b55d` | the optimizer step it corrects is not in 7.0.5 |
| `40702799b5` | the optimizer step it corrects is not in 7.0.5 |
| `ecba563f2f` | every account has its own FPM master, no cache is shared between owners |

## Open faults and limits

- Crashes that only the site's own script can cause, such as an object that changes itself while a function reads it, are not followed. PHP does not count them as security faults either: whoever writes the script can already run code as this account.
- `https://`, `ssl://` and `ftps://` streams check no certificate unless the page asks for it (`verify_peer`, `cafile`, `CN_match`). That is how PHP 5.4 was made; 5.6 was the first version that checks by default. `CN_match` compares with the common name only and does not know subject alternative names. The `curl` functions do check, with the certificates of the system.
- The timing fault of `openssl_private_decrypt()` with PKCS#1 v1.5 padding (CVE-2024-2408) is closed by OpenSSL, not by PHP: it is open where the system's OpenSSL does not reject such texts implicitly.
- `crypt()` without a salt, and the nonce of SOAP's digest login, still come from PHP's ordinary random numbers. Give `crypt()` a salt.
- Data from a visitor must never reach `unserialize()`, `extract()` or `preg_replace()` with the `e` modifier. No fix can make that safe in this version.
- A page that needs more than `memory_limit` can end its process instead of only its page; FPM starts a new one.
- A fault that is published after December 2026 is open until its fix is added here.

## Not built

`phar`, `imap`, `ldap`, `pgsql`, `bz2`, `snmp`, `odbc`, `wddx`, `xmlrpc`, `tidy`, `xsl` and PEAR are left out: fewer old parsers, and the sites this version is for do not use them.

## Files encoded with Zend Guard

Zend Guard Loader is not part of this and is not downloaded, because its licence does not allow it. An administrator who has the file for PHP 5.4 (64-bit, not thread safe) puts it in the module folder of this version and adds one file that loads it before OPcache:

| System | Module folder | File |
|---|---|---|
| Debian, Ubuntu | `/usr/lib/php/20100525` | `/etc/php/5.4/mods-available/zendguard.ini`, then `phpenmod -v 5.4 -s fpm zendguard` |
| Enterprise Linux | `/opt/remi/php54/root/usr/lib64/php/modules` | `/etc/opt/remi/php54/php.d/05-zendguard.ini` |

The file holds `; priority=05` and `zend_extension=` with the full path of the module. The loader reads only files that were encoded for PHP 5.4; files encoded for PHP 5.2 and earlier do not run on it.

## Changing it

1. Change the patch and its row here.
2. Raise the number after the dash in `PHP_SOURCE_VERSION`, in `build.sh` and in `xpanel-os`.

A server that has PHP 5.4 then builds the new one by itself after it gets the release.
