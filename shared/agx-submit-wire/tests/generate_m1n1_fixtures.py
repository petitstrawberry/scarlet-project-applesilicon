#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Independent wire oracle using pinned m1n1 Construct definitions, not Rust.
Run with m1n1's Python dependencies installed. No device/proxy connection.
"""
import pathlib,sys,subprocess
root=pathlib.Path(__file__).resolve().parents[3]
m1n1=root/'projects/aarch64-apple-limine-full/m1n1'
assert subprocess.check_output(['git','-C',str(m1n1),'rev-parse','HEAD'],text=True).strip()=='e132477af421247dbdad654e527ff230c0abfb71'
sys.path.insert(0,str(m1n1/'proxyclient'))
from m1n1.fw.agx.microsequence import (StartComputeCmd,FinalizeComputeCmd,Start3DCmd,Finalize3DCmd,StartTACmd,FinalizeTACmd,Attachment)
from m1n1.constructutils import Ver
out=pathlib.Path(__file__).parent/'fixtures'
q=0xffffffa000001000;stats=0xffffffa000002000;stamp=0xffffffa800003000;notif=0xffffffa8000040a8
job=0xffffffa000006000;buff=0xffffffa000007000;scene=0xffffffa000008000
unknown=job+0x900;jobbuf=job+0x910;flag=job+0x758;busy=job+0x870;overflow=job+0x874

def obj(cls,opcode,**fields):
 b=bytearray(cls.sizeof());b[0]=opcode
 o=cls.parse(b)
 for k,v in fields.items():setattr(o,k,v)
 return o

def build(o):return type(o).build(o)
Ver.set_version_key('G','G13')
for v in ['V12_3','V13_5']:
 Ver.set_version_key('V',v);modern=v=='V13_5'
 atts=[Attachment(0x1500000000,129,0x17,1),Attachment(0x1500008000,2,0x17,1)]+[Attachment(0,0,0,0) for _ in range(14)]
 s=obj(StartComputeCmd,0x29,unk_buf_addr=job,computeinfo_addr=job+0x70,stats_ptr=stats,cmdqueue_ptr=q,context_id=3,unk_28=1,counter1=17,counter2=5,unk_34=1,computeinfo2_addr=job+0x1fc,uuid=0x4321,attachments=atts,num_attachments=2,unk_flag_addr=job+0x305,counter=99,event_ctrl_buf_addr=notif)
 a=build(s)
 f=obj(FinalizeComputeCmd,0x2a,unkptr_4=stats,cmdqueue_ptr=q,context_id=3,computeinfo2_addr=job+0x1fc,uuid=0x4321,stamp=stamp,stamp_value=0x123400,restart_branch_offset=-(len(a)+4),unk_60=1,unkptr_71=job+0x305)
 (out/(v+'_compute.bin')).write_bytes(a+b'\x01\0\x80\0'+build(f)+b'\x18\0\0\x40')
 s=obj(Start3DCmd,0x24,struct1_addr=job+0x3c0,struct2_addr=job+0x80,buf_thing_addr=scene,stats_ptr=stats,busy_flag_ptr=busy,struct6_addr=overflow,struct7_addr=unknown,cmdqueue_ptr=q,workitem_ptr=job,context_id=3,unk_50=1,submission_id=17,buffer_mgr_slot=7,queue_cmd_count=0x100000005,unk_buf_ptr=flag,unk_buf2_ptr=jobbuf,uuid=0x4321,attachments=atts,num_attachments=2,counter=99,unkptr_19c=notif)
 a=build(s)
 f=obj(Finalize3DCmd,0x25,uuid=0x4321,stamp_addr=stamp,stamp_value=0x123400,buf_thing_addr=scene,buffer_mgr_addr=buff,unk_2c=1,stats_ptr=stats,struct7_addr=unknown,busy_flag_ptr=busy,cmdqueue_ptr=q,workitem_ptr=job,unk_5c=3,unk_buf_ptr=flag,restart_branch_offset=-(len(a)+4),unk_98=1)
 (out/(v+'_fragment.bin')).write_bytes(a+b'\x01\0\x01\0'+build(f)+b'\x18\0\0\x40')
 s=obj(StartTACmd,0x22,tiling_params_addr=job+0x3c0,struct2_addr=job+0x80,buffer_mgr_addr=buff,buf_thing_addr=scene,stats_ptr=stats,cmdqueue_ptr=q,context_id=3,unk_38=1,submission_id=17,buffer_mgr_slot=7,unk_48=0x100000005,struct3_addr=unknown,unkptr_5c=jobbuf,uuid=0x4321,counter=99,unkptr_180=notif,unk_178=int(modern))
 a=build(s)
 f=obj(FinalizeTACmd,0x23,buf_thing_addr=scene,buffer_mgr_addr=buff,stats_ptr=stats,cmdqueue_ptr=q,context_id=3,struct3_addr=unknown,uuid=0x4321,stamp_addr=stamp,stamp_value=0x123400,restart_branch_offset=-(len(a)+4))
 (out/(v+'_vertex.bin')).write_bytes(a+b'\x01\x01\0\0'+build(f)+b'\x18\0\0\x40')
 print(v,'fixtures generated')
