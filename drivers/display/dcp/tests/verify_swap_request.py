#!/usr/bin/env python3
"""Test the actual swap_submit body against a syscall-free RPC stub.

This checks bounded scratch reuse/error restoration, not DCP hardware behavior.
No Cargo dependencies or permanent target directory are created.
"""
import pathlib
import subprocess
import tempfile

root = pathlib.Path(__file__).resolve().parents[1]
source = (root / "src/iomfb.rs").read_text()
method = source[source.index("    pub fn swap_submit("):
                source.index("    /// Wait until D589")]
constants = "\n".join(line for line in source.splitlines()
                      if line.startswith("const SWAP_"))
harness = r'''
use std::mem;
fn write_u32(b:&mut [u8],i:usize,v:u32){b[i..i+4].copy_from_slice(&v.to_le_bytes());}
fn write_u64(b:&mut [u8],i:usize,v:u64){b[i..i+8].copy_from_slice(&v.to_le_bytes());}
#[derive(Clone,Copy)]pub struct OutputRect{pub x:u32,pub y:u32,pub width:u32,pub height:u32}
struct Iomfb{firmware_12_3:bool,surfaces_cleared:bool,swap_request:Vec<u8>,fail:bool,calls:usize}
impl Iomfb {
fn new(v12:bool)->Self{Self{firmware_12_3:v12,surfaces_cleared:false,
    swap_request:vec![0;if v12{SWAP_SUBMIT_SIZE_V12_3}else{SWAP_SUBMIT_SIZE_V13_5}],fail:false,calls:0}}
fn call(&mut self,tag:[u8;4],request:&[u8],out:&mut [u8])->Result<(),&'static str>{
    assert_eq!(&tag,b"A408");self.calls+=1;
    assert_eq!(u32::from_le_bytes(request[140..144].try_into().unwrap()),73);
    assert_eq!(u32::from_le_bytes(request[144..148].try_into().unwrap()),67);
    let offset=if self.firmware_12_3{SWAP_SURFACE_IOVA_OFFSET_V12_3}else{SWAP_SURFACE_IOVA_OFFSET_V13_5};
    assert_eq!(u64::from_le_bytes(request[offset+16..offset+24].try_into().unwrap()),0xf60000000);
    if self.fail{Err("injected RPC error")}else{out.fill(0);Ok(())}
}
METHOD
}
fn submit(i:&mut Iomfb)->Result<(),&'static str>{i.swap_submit(1,0xf60000000,73,67,320,OutputRect{x:0,y:0,width:73,height:67})}
#[test]fn reuse_same_allocation_for_both_firmware_layouts(){
    for old in [true,false]{let mut i=Iomfb::new(old);let ptr=i.swap_request.as_ptr();let cap=i.swap_request.capacity();
        submit(&mut i).unwrap();submit(&mut i).unwrap();assert!(i.surfaces_cleared);assert_eq!(i.calls,2);
        assert_eq!(ptr,i.swap_request.as_ptr());assert_eq!(cap,i.swap_request.capacity());}
}
#[test]fn restore_scratch_on_rpc_failure(){for old in [true,false]{let mut i=Iomfb::new(old);let ptr=i.swap_request.as_ptr();let len=i.swap_request.len();i.fail=true;
    assert!(submit(&mut i).is_err());assert!(!i.surfaces_cleared);assert_eq!(ptr,i.swap_request.as_ptr());assert_eq!(len,i.swap_request.len());}}
#[test]fn reentrant_scratch_use_rejected_without_fallback(){let mut i=Iomfb::new(false);let _owned=mem::take(&mut i.swap_request);
    assert!(submit(&mut i).is_err());assert_eq!(i.calls,0);assert_eq!(i.swap_request.capacity(),0);}
'''.replace("METHOD", method)

with tempfile.TemporaryDirectory(prefix="scarlet-dcp-swap-test-") as directory:
    directory = pathlib.Path(directory)
    test = directory / "test.rs"
    binary = directory / "tests"
    test.write_text(constants + "\n" + harness)
    subprocess.run(["rustc", "--edition=2024", "-Dwarnings", "--test", str(test),
                    "-o", str(binary)], check=True)
    subprocess.run([str(binary)], check=True)
