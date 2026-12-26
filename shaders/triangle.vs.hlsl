// Un pipeline graphique ordinaire, en deux fichiers : celui-ci et triangle.ps.hlsl.
// Il sert de témoin : s'il échoue, le problème ne vient pas des shaders.

cbuffer Scene : register(b0)
{
    float4x4 VueProjection;
    float4 Teinte;
};

struct Entree
{
    float3 position : POSITION;
    float3 normale : NORMAL;
    float2 uv : TEXCOORD0;
};

struct Sortie
{
    float4 position : SV_Position;
    float3 normale : NORMAL;
    float2 uv : TEXCOORD0;
};

Sortie main(Entree entree)
{
    Sortie sortie;
    sortie.position = mul(VueProjection, float4(entree.position, 1.0));
    sortie.normale = entree.normale;
    sortie.uv = entree.uv;
    return sortie;
}
