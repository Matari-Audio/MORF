const SPV_OPS: &str = "Undef=1 ExtInstImport=11 ExtInst=12 Capability=17 MemoryModel=14 EntryPoint=15 ExecutionMode=16 Decorate=71 MemberDecorate=72 TypeVoid=19 TypeBool=20 TypeInt=21 \
    TypeFloat=22 TypeVector=23 TypeImage=25 TypeSampledImage=27 TypeArray=28 TypeRuntimeArray=29 TypeStruct=30 TypePointer=32 TypeFunction=33 ConstantTrue=41 ConstantFalse=42 Constant=43 \
    ConstantComposite=44 SpecConstantTrue=48 SpecConstantFalse=49 Function=54 FunctionEnd=56 Variable=59 Load=61 Store=62 AccessChain=65 VectorShuffle=79 CompositeConstruct=80 CompositeExtract=81 \
    ImageFetch=95 ImageRead=98 ImageWrite=99 Image=100 ImageSampleExplicitLod=88 ConvertFToU=109 ConvertFToS=110 ConvertSToF=111 ConvertUToF=112 Bitcast=124 SNegate=126 FNegate=127 IAdd=128 FAdd=129 ISub=130 FSub=131 IMul=132 FMul=133 UDiv=134 FDiv=136 UMod=137 SMod=139 FMod=141 \
    VectorTimesScalar=142 Dot=148 Any=154 All=155 LogicalOr=166 LogicalAnd=167 LogicalNot=168 Select=169 IEqual=170 INotEqual=171 UGreaterThan=172 SGreaterThan=173 UGreaterThanEqual=174 SGreaterThanEqual=175 ULessThan=176 SLessThan=177 ULessThanEqual=178 SLessThanEqual=179 FOrdEqual=180 FUnordEqual=181 FOrdNotEqual=182 FUnordNotEqual=183 FOrdLessThan=184 FUnordLessThan=185 FOrdGreaterThan=186 FUnordGreaterThan=187 \
    FOrdLessThanEqual=188 FUnordLessThanEqual=189 FOrdGreaterThanEqual=190 FUnordGreaterThanEqual=191 ShiftRightLogical=194 ShiftRightArithmetic=195 ShiftLeftLogical=196 BitwiseOr=197 BitwiseXor=198 BitwiseAnd=199 BitReverse=204 ControlBarrier=224 AtomicCompareExchange=230 Phi=245 LoopMerge=246 SelectionMerge=247 \
    Label=248 Branch=249 BranchConditional=250 Switch=251 Kill=252 Return=253";
const SPV_ENUMS: &str = "SpecId=1 Shader=1 Logical=0 GLSL450=1 Vertex=0 Fragment=4 GLCompute=5 OriginUpperLeft=7 LocalSize=17 ArrayStride=6 Block=2 BuiltIn=11 Flat=14 NonWritable=24 NonReadable=25 \
    Location=30 Binding=33 DescriptorSet=34 Offset=35 Position=0 PointSize=1 ClipDistance=3 CullDistance=4 VertexIndex=42 InstanceIndex=43 FragCoord=15 WorkgroupSize=25 GlobalInvocationId=28 WorkgroupId=26 LocalInvocationId=27 \
    UniformConstant=0 Input=1 Output=3 Workgroup=4 Function=7 PushConstant=9 StorageBuffer=12 None=0 2D=1 Unknown=0 Rgba16f=2 R32f=3 Rgba8=4 Lod=2 \
    Round=1 FAbs=4 FSign=6 Floor=8 Ceil=9 Fract=10 Sin=13 Cos=14 Atan2=25 Pow=26 Exp=27 Log=28 Exp2=29 Log2=30 Sqrt=31 FMin=37 UMin=38 SMin=39 FMax=40 UMax=41 SMax=42 FClamp=43 UClamp=44 SClamp=45 FMix=46 Step=48 SmoothStep=49 Length=66 Normalize=69";

fn spv_lookup(table: &str, name: &str) -> Option<u32> {
    table.split_ascii_whitespace().find_map(|kv| {
        kv.split_once('=')
            .filter(|&(k, _)| k == name)
            .and_then(|(_, v)| v.parse().ok())
    })
}

fn spv_id<'a>(names: &mut std::collections::HashMap<&'a str, u32>, name: &'a str) -> u32 {
    let next = names.len() as u32 + 1;
    *names.entry(name).or_insert(next)
}

/// Assembles `spirv-dis` text (one instruction per line) into a SPIR-V 1.3 module. Like `spirv-as`, every
/// `%name` gets the next id at its first appearance; `OpConstant` literals of `OpTypeFloat` types are `f32`.
pub(crate) fn assemble_spirv(text: &str) -> Result<Vec<u32>, &'static str> {
    const BAD: &str = "malformed SPIR-V assembly";
    let (mut names, mut floats, mut body) = (
        std::collections::HashMap::with_capacity(text.len() / 24),
        Vec::new(),
        Vec::with_capacity(4096),
    );
    let mut toks = Vec::with_capacity(16);
    let mut words: Vec<u32> = Vec::with_capacity(16);
    for line in text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with(';'))
    {
        toks.clear();
        toks.extend(line.split_ascii_whitespace());
        let (result, rest) = match toks.as_slice() {
            [r, "=", rest @ ..] => (Some(r.strip_prefix('%').ok_or(BAD)?), rest),
            rest => (None, rest),
        };
        let (op, args) = rest.split_first().ok_or(BAD)?;
        let opcode = op
            .strip_prefix("Op")
            .and_then(|o| spv_lookup(SPV_OPS, o))
            .ok_or(BAD)?;
        let rid = result.map(|r| spv_id(&mut names, r));
        words.clear();
        for &t in args {
            if let Some(n) = t.strip_prefix('%') {
                words.push(spv_id(&mut names, n));
            } else if let Some(s) = t.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                let mut bytes = s.as_bytes().to_vec();
                bytes.resize((s.len() + 4) & !3, 0);
                words.extend(
                    bytes
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|&w| u32::from_le_bytes(w)),
                );
            } else if let Some(v) = t
                .split('|')
                .try_fold(0, |acc, e| spv_lookup(SPV_ENUMS, e).map(|v| acc | v))
            {
                words.push(v);
            } else if opcode == 43 && words.first().is_some_and(|ty| floats.contains(ty)) {
                words.push(t.parse::<f32>().map_err(|_| BAD)?.to_bits());
            } else {
                words.push(t.parse::<i64>().map_err(|_| BAD)? as u32);
            }
        }
        if let Some(rid) = rid {
            if opcode == 22 {
                floats.push(rid);
            }
            words.insert(
                usize::from(!(op.starts_with("OpType") || matches!(opcode, 11 | 248))),
                rid,
            );
        }
        body.push(((words.len() as u32 + 1) << 16) | opcode);
        body.extend_from_slice(&words);
    }
    Ok([
        &[0x0723_0203, 0x0001_0300, 0, names.len() as u32 + 1, 0][..],
        &body,
    ]
    .concat())
}
