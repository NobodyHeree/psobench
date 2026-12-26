// Accès direct au tas de descripteurs (Shader Model 6.6) : les ressources sont
// prises par indice, sans table dans la signature racine.

cbuffer Indices : register(b0)
{
    uint IndiceSource;
    uint IndiceSortie;
    uint IndiceFiltre;
};

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    Texture2D<float4> source = ResourceDescriptorHeap[IndiceSource];
    RWTexture2D<float4> sortie = ResourceDescriptorHeap[IndiceSortie];
    SamplerState filtre = SamplerDescriptorHeap[IndiceFiltre];

    float2 uv = (id.xy + 0.5) / 256.0;
    sortie[id.xy] = source.SampleLevel(filtre, uv, 0);
}
