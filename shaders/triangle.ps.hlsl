cbuffer Scene : register(b0)
{
    float4x4 VueProjection;
    float4 Teinte;
};

Texture2D<float4> Albedo : register(t0);
SamplerState Filtre : register(s0);

struct Entree
{
    float4 position : SV_Position;
    float3 normale : NORMAL;
    float2 uv : TEXCOORD0;
};

float4 main(Entree entree) : SV_Target0
{
    float3 lumiere = normalize(float3(0.3, 0.8, 0.5));
    float eclairage = saturate(dot(normalize(entree.normale), lumiere));
    return Albedo.Sample(Filtre, entree.uv) * Teinte * (0.2 + 0.8 * eclairage);
}
