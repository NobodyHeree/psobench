// Indexation non uniforme d'un tableau de textures non borné : l'indice change
// d'un pixel à l'autre. Ce fichier n'a pas de vertex shader : psobench en génère un.

Texture2D<float4> Textures[] : register(t0, space1);
SamplerState Filtre : register(s0);

cbuffer Parametres : register(b0)
{
    uint Decalage;
    float Intensite;
};

float4 main(float4 position : SV_Position, float2 uv : TEXCOORD0, nointerpolation uint materiau : MATERIAU0) : SV_Target0
{
    uint indice = materiau + Decalage;
    float4 couleur = Textures[NonUniformResourceIndex(indice)].Sample(Filtre, uv);
    return couleur * Intensite;
}
