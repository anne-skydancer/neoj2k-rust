// SPDX-License-Identifier: BSD-2-Clause
#![forbid(unsafe_code)]
use neo_j2k::{DecodeParams, DecodeTarget, Decoder, DecoderConfig, OutputPlane, SampleType};
use std::io::{BufRead, Write};

struct Case { input: Vec<u8>, storage: Vec<u8>, expected: Vec<u8>, planes: Vec<OutputPlane>, w: usize, h: usize, c: usize }
impl Case {
    fn decode(&mut self) -> Result<(), String> {
        let mut codec = Decoder::new(DecoderConfig::default());
        let header = codec.read_header(&self.input).map_err(|e|format!("header: {e:?}"))?;
        if header.components.len()!=self.c || header.components.iter().any(|c|(c.width as usize,c.height as usize,c.precision,c.signed)!=(self.w,self.h,8,false)) {
            return Err("geometry differs".into());
        }
        let truncated = codec.decode_into(std::hint::black_box(&self.input), DecodeParams::default(), SampleType::U8,
            &mut [DecodeTarget{bytes:&mut self.storage,planes:&self.planes}]).map_err(|e|format!("decode: {e:?}"))?;
        if truncated {return Err("incomplete decode".into());} Ok(())
    }
    fn guards(&self)->Result<(),String> {
        if self.storage[..64].iter().chain(self.storage[self.storage.len()-64..].iter()).any(|&v|v!=0xcd) {
            Err("output guard overwritten".into())
        }else{Ok(())}
    }
    fn verify(&mut self)->Result<(),String> {
        self.storage.fill(0xcd);self.decode()?;self.guards()?;
        if self.storage[64..self.storage.len()-64]!=self.expected {return Err("output is not repeatable".into());}Ok(())
    }
    fn check(&self)->Result<(),String> {
        self.guards()?;
        if self.storage[64..self.storage.len()-64]!=self.expected{return Err("output is not repeatable".into());}Ok(())
    }
    fn load(f:&[&str])->Result<Self,String> {
        if f.len()!=6{return Err("bad load command".into());}
        let parse=|s:&str|s.parse::<usize>().map_err(|e|e.to_string());
        let (w,h,c)=(parse(f[3])?,parse(f[4])?,parse(f[5])?);
        if w==0 || h==0 || w>8192 || h>8192 || !(1..=4).contains(&c){return Err("outside adapter scope".into());}
        let mut case=Self{input:std::fs::read(f[1]).map_err(|e|e.to_string())?,storage:vec![0xcd;w*h*c+128],expected:vec![],
            planes:(0..c).map(|i|OutputPlane{component:i as u32,offset:64+i,row_stride:(w*c) as isize,sample_stride:c}).collect(),w,h,c};
        case.decode()?;case.guards()?;case.expected=case.storage[64..case.storage.len()-64].to_vec();case.verify()?;
        std::fs::write(f[2],&case.expected).map_err(|e|e.to_string())?;Ok(case)
    }
}
fn main() {
    let mut current:Option<Case>=None;
    println!("{{\"ready\":true}}");std::io::stdout().flush().unwrap();
    for line in std::io::stdin().lock().lines() {
        let line=match line {Ok(l)=>l,Err(_)=>break};let f:Vec<_>=line.split('\t').collect();
        let result=(||->Result<String,String>{
            if f.first()==Some(&"load") {current=None;current=Some(Case::load(&f)?);return Ok("{\"loaded\":true,\"validated\":true}".into());}
            if f.len()!=3 || f[0]!="batch" {return Err("invalid command".into());}
            let n=f[1].parse::<usize>().map_err(|e|e.to_string())?;let warm=f[2].parse::<usize>().map_err(|e|e.to_string())?;
            if !(1..=100000).contains(&n)||warm>1000{return Err("invalid batch".into());}
            let case=current.as_mut().ok_or("no loaded case")?;case.check()?;for _ in 0..warm{case.decode()?;}
            case.storage.fill(0xcd);
            let start=std::time::Instant::now();for _ in 0..n{case.decode()?;}
            let us=start.elapsed().as_secs_f64()*1e6/n as f64;std::hint::black_box(&case.storage);case.check()?;
            Ok(format!("{{\"us\":{us:.9},\"validated\":true}}"))
        })();
        match result {Ok(s)=>println!("{s}"),Err(e)=>{current=None;println!("{{\"error\":{:?}}}",e);}}
        std::io::stdout().flush().unwrap();
    }
}
