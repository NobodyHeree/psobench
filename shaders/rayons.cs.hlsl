// Lancer de rayons en ligne (RayQuery, DXR 1.1) depuis un shader de calcul.
// Une carte sans DXR 1.1 doit refuser ce pipeline proprement.

RaytracingAccelerationStructure Scene : register(t0);
RWTexture2D<float4> Sortie : register(u0);

cbuffer Camera : register(b0)
{
    float3 Origine;
    float Portee;
};

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    RayDesc rayon;
    rayon.Origin = Origine;
    rayon.Direction = normalize(float3((id.xy + 0.5) / 256.0 * 2.0 - 1.0, 1.0));
    rayon.TMin = 0.01;
    rayon.TMax = Portee;

    RayQuery<RAY_FLAG_CULL_NON_OPAQUE | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> requete;
    requete.TraceRayInline(Scene, RAY_FLAG_NONE, 0xFF, rayon);
    while (requete.Proceed())
    {
    }

    float4 couleur = float4(0, 0, 0, 1);
    if (requete.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
    {
        float2 b = requete.CommittedTriangleBarycentrics();
        couleur = float4(1 - b.x - b.y, b.x, b.y, requete.CommittedRayT() / Portee);
    }
    Sortie[id.xy] = couleur;
}
