This is xattr 0.2.3 from crates.io, with its original licenses. The only code
change is to use ENODATA on Linux/Android, matching the old ENOATTR alias.
Remove this patch when the GPUI dependency chain no longer uses xattr 0.2.
